use std::collections::BTreeSet;
use std::time::Instant;

use futures_util::TryStreamExt;
use mongodb::bson::{self, doc, Bson, Document};
use mongodb::options::{ClientOptions, Tls, TlsOptions};
use mongodb::Client;
use serde_json::{json, Value};

use crate::db::export_io::{
    build_suggested_filename, safe_filename_part, ExportContext, ExportSink, SimpleZipWriter,
};
use crate::db::utils::{
    parse_csv, parse_json_records, percent_encode_userinfo, value_to_csv_cell,
};
use crate::models::{
    ConnectionProfile, CreateDatabaseRequest, CreateTableRequest, DataFormat, DatabaseNode,
    DbEngine, DeleteRowRequest, DropDatabaseRequest, DropTableRequest, EntityNode, ExportRequest,
    ExportResponse, ImportRequest, ImportResponse, InsertRowRequest, QueryResult, ResultKind,
    SchemaOverview, TlsMode, UpdateRowRequest,
};

pub struct MongoConnection {
    pub client: Client,
    pub server_version: String,
    pub default_database: String,
}

impl MongoConnection {
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, String> {
        let uri = if let Some(u) = profile
            .connection_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            u.to_string()
        } else {
            let auth = match (
                profile.username.as_deref().filter(|s| !s.is_empty()),
                profile.password.as_deref().filter(|s| !s.is_empty()),
            ) {
                (Some(u), Some(p)) => format!(
                    "{}:{}@",
                    percent_encode_userinfo(u),
                    percent_encode_userinfo(p)
                ),
                (Some(u), None) => format!("{}@", percent_encode_userinfo(u)),
                _ => String::new(),
            };
            let db = profile
                .database
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("admin");
            format!("mongodb://{auth}{}:{}/{db}", profile.host, profile.port)
        };

        let mut opts = ClientOptions::parse(&uri)
            .await
            .map_err(|e| format!("Invalid MongoDB URI: {e}"))?;
        opts.connect_timeout = Some(std::time::Duration::from_secs(12));
        opts.server_selection_timeout = Some(std::time::Duration::from_secs(12));

        match profile.tls_mode {
            TlsMode::Disable => {}
            TlsMode::Require => {
                opts.tls = Some(Tls::Enabled(TlsOptions::default()));
            }
            TlsMode::InsecureSkipVerify => {
                let tls_opts = TlsOptions::builder()
                    .allow_invalid_certificates(true)
                    .build();
                opts.tls = Some(Tls::Enabled(tls_opts));
            }
        }

        let default_database = profile
            .database
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| opts.default_database.clone())
            .unwrap_or_else(|| "test".to_string());

        let client =
            Client::with_options(opts).map_err(|e| format!("MongoDB client error: {e}"))?;

        let build_info = client
            .database("admin")
            .run_command(doc! { "buildInfo": 1 })
            .await
            .map_err(|e| format!("MongoDB connection failed: {e}"))?;
        let version = build_info
            .get_str("version")
            .map(|v| format!("MongoDB {v}"))
            .unwrap_or_else(|_| "MongoDB".to_string());

        Ok(Self {
            client,
            server_version: version,
            default_database,
        })
    }

    pub async fn introspect(&self) -> Result<SchemaOverview, String> {
        let db_names = self
            .client
            .list_database_names()
            .await
            .unwrap_or_else(|_| vec![self.default_database.clone()]);

        let mut databases = Vec::new();
        for db_name in db_names {
            if matches!(db_name.as_str(), "admin" | "local" | "config")
                && db_name != self.default_database
            {
                continue;
            }
            let db = self.client.database(&db_name);
            let col_names = db.list_collection_names().await.unwrap_or_default();
            let mut entities = Vec::with_capacity(col_names.len());
            for cname in col_names {
                let count = db
                    .collection::<Document>(&cname)
                    .estimated_document_count()
                    .await
                    .ok()
                    .map(|n| n as i64);
                entities.push(EntityNode {
                    name: cname,
                    entity_type: "collection".to_string(),
                    row_count: count,
                    detail: None,
                    columns: Vec::new(),
                });
            }
            entities.sort_by(|a, b| a.name.cmp(&b.name));
            databases.push(DatabaseNode {
                name: db_name,
                entities,
            });
        }

        let server_databases = databases.iter().map(|d| d.name.clone()).collect();
        Ok(SchemaOverview {
            engine: DbEngine::Mongodb,
            databases,
            server_databases,
        })
    }

    pub async fn create_database(&self, req: &CreateDatabaseRequest) -> Result<String, String> {
        let name = req.database_name.trim();
        if name.is_empty() {
            return Err("Database name cannot be empty".to_string());
        }
        let col_name = req
            .initial_collection
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        self.client
            .database(name)
            .create_collection(col_name)
            .await
            .map_err(|e| format!("MongoDB create database/collection failed: {e}"))?;
        Ok(format!(
            "Created MongoDB database '{name}' with collection '{col_name}'"
        ))
    }

    pub async fn drop_database(&self, req: &DropDatabaseRequest) -> Result<String, String> {
        let name = req.database_name.trim();
        if name.is_empty() {
            return Err("Database name cannot be empty".to_string());
        }
        self.client
            .database(name)
            .drop()
            .await
            .map_err(|e| format!("MongoDB drop database failed: {e}"))?;
        Ok(format!("Dropped MongoDB database '{name}'"))
    }

    pub async fn create_table(&self, req: &CreateTableRequest) -> Result<String, String> {
        let col_name = req.table_name.trim();
        if col_name.is_empty() {
            return Err("Collection name cannot be empty".to_string());
        }
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_database);
        self.client
            .database(db_name)
            .create_collection(col_name)
            .await
            .map_err(|e| format!("MongoDB create collection failed: {e}"))?;
        Ok(format!("Created collection '{db_name}.{col_name}'"))
    }

    pub async fn drop_table(&self, req: &DropTableRequest) -> Result<String, String> {
        let col_name = req.table_name.trim();
        if col_name.is_empty() {
            return Err("Collection name cannot be empty".to_string());
        }
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_database);
        self.client
            .database(db_name)
            .collection::<Document>(col_name)
            .drop()
            .await
            .map_err(|e| format!("MongoDB drop collection failed: {e}\nDetails: {e:#?}"))?;
        Ok(format!("Dropped collection '{db_name}.{col_name}'"))
    }

    pub async fn insert_row(&self, req: &InsertRowRequest) -> Result<String, String> {
        let col_name = req.table.trim();
        if col_name.is_empty() {
            return Err("Collection name cannot be empty".to_string());
        }
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_database);
        let bdoc = json_to_bson_doc(&Value::Object(req.values.clone()))?;
        let res = self
            .client
            .database(db_name)
            .collection::<Document>(col_name)
            .insert_one(bdoc)
            .await
            .map_err(|e| format!("MongoDB insertOne failed: {e}\nDetails: {e:#?}"))?;
        Ok(format!(
            "Inserted document into '{db_name}.{col_name}' (_id: {})",
            res.inserted_id
        ))
    }

    pub async fn update_row(&self, req: &UpdateRowRequest) -> Result<String, String> {
        let col_name = req.table.trim();
        if col_name.is_empty() {
            return Err("Collection name cannot be empty".to_string());
        }
        if req.match_values.is_empty() {
            return Err("Cannot update document without matching filter (e.g. _id)".to_string());
        }
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_database);
        let filter = json_to_bson_doc(&Value::Object(req.match_values.clone()))?;
        let mut set_map = req.new_values.clone();
        set_map.remove("_id");
        let set_doc = json_to_bson_doc(&Value::Object(set_map))?;
        let res = self
            .client
            .database(db_name)
            .collection::<Document>(col_name)
            .update_one(filter, doc! { "$set": set_doc })
            .await
            .map_err(|e| format!("MongoDB updateOne failed: {e}\nDetails: {e:#?}"))?;
        Ok(format!(
            "Matched {}, modified {} document(s) in '{db_name}.{col_name}'",
            res.matched_count, res.modified_count
        ))
    }

    pub async fn delete_row(&self, req: &DeleteRowRequest) -> Result<String, String> {
        let col_name = req.table.trim();
        if col_name.is_empty() {
            return Err("Collection name cannot be empty".to_string());
        }
        if req.match_values.is_empty() {
            return Err("Cannot delete document without matching filter (e.g. _id)".to_string());
        }
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_database);
        let filter = json_to_bson_doc(&Value::Object(req.match_values.clone()))?;
        let res = self
            .client
            .database(db_name)
            .collection::<Document>(col_name)
            .delete_one(filter)
            .await
            .map_err(|e| format!("MongoDB deleteOne failed: {e}\nDetails: {e:#?}"))?;
        Ok(format!(
            "Deleted {} document(s) from '{db_name}.{col_name}'",
            res.deleted_count
        ))
    }

    /// Execute a MongoDB query. Accepts either:
    /// 1) Structured JSON command:
    ///    `{ "database": "mydb", "collection": "users", "action": "find", "filter": {}, "limit": 50 }`
    ///    Supported actions: find, count, insertOne, insertMany, updateMany, deleteMany, aggregate, runCommand
    /// 2) Shell shorthand:
    ///    `db.users.find({"active": true})` or `db.users.aggregate([...])`
    pub async fn execute_query(
        &self,
        query: &str,
        database_override: Option<&str>,
    ) -> Result<QueryResult, String> {
        let started = Instant::now();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err("MongoDB query is empty".to_string());
        }

        let cmd_json: Value = if trimmed.starts_with('{') {
            serde_json::from_str(trimmed)
                .map_err(|e| format!("Invalid MongoDB JSON command: {e}"))?
        } else {
            parse_mongo_shell_shorthand(trimmed)?
        };

        let obj = cmd_json
            .as_object()
            .ok_or_else(|| "MongoDB query must be a JSON object".to_string())?;

        let db_name = obj
            .get("database")
            .and_then(Value::as_str)
            .or(database_override)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_database);

        let db = self.client.database(db_name);
        let action = obj
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("find");

        if action == "runCommand" {
            let command_val = obj
                .get("command")
                .cloned()
                .ok_or_else(|| "runCommand requires a 'command' JSON object".to_string())?;
            let command_doc = json_to_bson_doc(&command_val)?;
            let res = db
                .run_command(command_doc)
                .await
                .map_err(|e| format!("MongoDB runCommand failed: {e}"))?;
            let res_json = bson_doc_to_json(&res);
            return Ok(QueryResult {
                kind: ResultKind::Documents,
                columns: Vec::new(),
                rows: Vec::new(),
                documents: vec![res_json],
                affected_rows: None,
                execution_time_ms: started.elapsed().as_millis() as u64,
                message: Some(format!("Executed runCommand on '{db_name}'")),
            });
        }

        let collection_name = obj
            .get("collection")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "MongoDB query requires a 'collection' name".to_string())?;
        let coll = db.collection::<Document>(collection_name);

        match action {
            "find" => {
                let filter = match obj.get("filter") {
                    Some(v) => json_to_bson_doc(v)?,
                    None => doc! {},
                };
                let limit = obj.get("limit").and_then(Value::as_i64).unwrap_or(100);
                let mut find_req = coll.find(filter).limit(limit);
                if let Some(sort_v) = obj.get("sort") {
                    find_req = find_req.sort(json_to_bson_doc(sort_v)?);
                }
                if let Some(proj_v) = obj.get("projection") {
                    find_req = find_req.projection(json_to_bson_doc(proj_v)?);
                }
                let cursor = find_req
                    .await
                    .map_err(|e| format!("MongoDB find failed: {e}"))?;
                let docs: Vec<Document> = cursor
                    .try_collect()
                    .await
                    .map_err(|e| format!("MongoDB cursor error: {e}"))?;
                let json_docs: Vec<Value> = docs.iter().map(bson_doc_to_json).collect();
                let count = json_docs.len();
                Ok(QueryResult {
                    kind: ResultKind::Documents,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: json_docs,
                    affected_rows: None,
                    execution_time_ms: started.elapsed().as_millis() as u64,
                    message: Some(format!(
                        "Found {count} document(s) in {db_name}.{collection_name}"
                    )),
                })
            }
            "count" => {
                let filter = match obj.get("filter") {
                    Some(v) => json_to_bson_doc(v)?,
                    None => doc! {},
                };
                let count = coll
                    .count_documents(filter)
                    .await
                    .map_err(|e| format!("MongoDB count failed: {e}"))?;
                Ok(QueryResult {
                    kind: ResultKind::Documents,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: vec![json!({ "count": count })],
                    affected_rows: None,
                    execution_time_ms: started.elapsed().as_millis() as u64,
                    message: Some(format!("Counted {count} document(s)")),
                })
            }
            "aggregate" => {
                let pipeline_arr = obj
                    .get("pipeline")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "aggregate requires a 'pipeline' array".to_string())?;
                let mut pipeline = Vec::with_capacity(pipeline_arr.len());
                for stage in pipeline_arr {
                    pipeline.push(json_to_bson_doc(stage)?);
                }
                let cursor = coll
                    .aggregate(pipeline)
                    .await
                    .map_err(|e| format!("MongoDB aggregate failed: {e}"))?;
                let docs: Vec<Document> = cursor
                    .try_collect()
                    .await
                    .map_err(|e| format!("MongoDB aggregate cursor error: {e}"))?;
                let json_docs: Vec<Value> = docs.iter().map(bson_doc_to_json).collect();
                let count = json_docs.len();
                Ok(QueryResult {
                    kind: ResultKind::Documents,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: json_docs,
                    affected_rows: None,
                    execution_time_ms: started.elapsed().as_millis() as u64,
                    message: Some(format!("Aggregation returned {count} document(s)")),
                })
            }
            "insertOne" => {
                let doc_val = obj
                    .get("document")
                    .ok_or_else(|| "insertOne requires a 'document' object".to_string())?;
                let bdoc = json_to_bson_doc(doc_val)?;
                let res = coll
                    .insert_one(bdoc)
                    .await
                    .map_err(|e| format!("MongoDB insertOne failed: {e}"))?;
                Ok(QueryResult {
                    kind: ResultKind::Documents,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: vec![json!({ "insertedId": format!("{}", res.inserted_id) })],
                    affected_rows: Some(1),
                    execution_time_ms: started.elapsed().as_millis() as u64,
                    message: Some("Inserted 1 document".to_string()),
                })
            }
            "insertMany" => {
                let docs_arr = obj
                    .get("documents")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "insertMany requires a 'documents' array".to_string())?;
                let mut bdocs = Vec::with_capacity(docs_arr.len());
                for d in docs_arr {
                    bdocs.push(json_to_bson_doc(d)?);
                }
                let res = coll
                    .insert_many(bdocs)
                    .await
                    .map_err(|e| format!("MongoDB insertMany failed: {e}"))?;
                let count = res.inserted_ids.len() as u64;
                Ok(QueryResult {
                    kind: ResultKind::Documents,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: vec![json!({ "insertedCount": count })],
                    affected_rows: Some(count),
                    execution_time_ms: started.elapsed().as_millis() as u64,
                    message: Some(format!("Inserted {count} document(s)")),
                })
            }
            "updateMany" => {
                let filter = match obj.get("filter") {
                    Some(v) => json_to_bson_doc(v)?,
                    None => doc! {},
                };
                let update_val = obj
                    .get("update")
                    .ok_or_else(|| "updateMany requires an 'update' object".to_string())?;
                let update_doc = json_to_bson_doc(update_val)?;
                let res = coll
                    .update_many(filter, update_doc)
                    .await
                    .map_err(|e| format!("MongoDB updateMany failed: {e}"))?;
                Ok(QueryResult {
                    kind: ResultKind::Documents,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: vec![json!({
                        "matchedCount": res.matched_count,
                        "modifiedCount": res.modified_count
                    })],
                    affected_rows: Some(res.modified_count),
                    execution_time_ms: started.elapsed().as_millis() as u64,
                    message: Some(format!(
                        "Matched {}, modified {}",
                        res.matched_count, res.modified_count
                    )),
                })
            }
            "deleteMany" => {
                let filter = match obj.get("filter") {
                    Some(v) => json_to_bson_doc(v)?,
                    None => doc! {},
                };
                let res = coll
                    .delete_many(filter)
                    .await
                    .map_err(|e| format!("MongoDB deleteMany failed: {e}"))?;
                Ok(QueryResult {
                    kind: ResultKind::Documents,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    documents: vec![json!({ "deletedCount": res.deleted_count })],
                    affected_rows: Some(res.deleted_count),
                    execution_time_ms: started.elapsed().as_millis() as u64,
                    message: Some(format!("Deleted {} document(s)", res.deleted_count)),
                })
            }
            other => Err(format!(
                "Unsupported MongoDB action '{other}'. Use find, count, aggregate, insertOne, insertMany, updateMany, deleteMany, or runCommand."
            )),
        }
    }

    pub async fn export_data(
        &self,
        req: &ExportRequest,
        ctx: &ExportContext,
    ) -> Result<ExportResponse, String> {
        if req.format == DataFormat::Sql {
            return Err(
                "SQL dump format is not supported for MongoDB. Use JSON, NDJSON, or CSV."
                    .to_string(),
            );
        }

        ctx.check_cancelled()?;

        let db_name = req
            .database
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.default_database.clone());
        let db = self.client.database(&db_name);

        let filter_doc: Document = if let Some(raw) =
            req.where_clause.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            let val: Value = serde_json::from_str(raw)
                .map_err(|e| format!("Invalid MongoDB JSON filter: {e}"))?;
            json_to_bson_doc(&val)?
        } else {
            doc! {}
        };

        let targets = if req.targets.is_empty() {
            db.list_collection_names()
                .await
                .map_err(|e| format!("Failed to list MongoDB collections: {e}"))?
        } else {
            req.targets.clone()
        };

        let targets_total = targets.len();
        ctx.emit("preparing", None, 0, targets_total, 0, 0);

        if targets.is_empty() {
            return Err(format!(
                "No collections found to export in database '{db_name}'"
            ));
        }

        let is_zip = req.format == DataFormat::Csv && targets.len() > 1;
        let suggested_filename = build_suggested_filename(
            &format!("{db_name}_mongo"),
            &targets,
            req.format,
            is_zip,
            req.compress,
        );
        let mut sink = ExportSink::create(req.output_path.as_deref(), req.compress, is_zip)?;
        let warnings = Vec::new();

        let export_res: Result<u64, String> = async {
            let mut total_records: u64 = 0;

            match req.format {
                DataFormat::Json => {
                    let single = targets.len() == 1;
                    sink.write_str(if single { "[\n" } else { "{\n" })?;

                    for (t_idx, col) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(col),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        if !single {
                            if t_idx > 0 {
                                sink.write_str(",\n")?;
                            }
                            let key_json = serde_json::to_string(col)
                                .map_err(|e| format!("JSON key error: {e}"))?;
                            sink.write_str(&format!("  {key_json}: [\n"))?;
                        }

                        let coll = db.collection::<Document>(col);
                        let mut find = coll.find(filter_doc.clone());
                        if let Some(limit) = req.row_limit {
                            find = find.limit(limit as i64);
                        }
                        let mut cursor = find
                            .await
                            .map_err(|e| format!("Failed to export collection '{col}': {e}"))?;

                        let indent = if single { "  " } else { "    " };
                        let mut first_doc = true;
                        while let Some(doc) = cursor
                            .try_next()
                            .await
                            .map_err(|e| format!("Cursor error exporting '{col}': {e}"))?
                        {
                            if !first_doc {
                                sink.write_str(",\n")?;
                            }
                            first_doc = false;
                            let val = bson_doc_to_json(&doc);
                            let line = serde_json::to_string(&val)
                                .map_err(|e| format!("JSON serialize error: {e}"))?;
                            sink.write_str(indent)?;
                            sink.write_str(&line)?;
                            total_records += 1;

                            if total_records.is_multiple_of(500) {
                                ctx.check_cancelled()?;
                                ctx.emit(
                                    "exporting",
                                    Some(col),
                                    t_idx,
                                    targets_total,
                                    total_records,
                                    sink.bytes_written_approx(),
                                );
                            }
                        }

                        if !single {
                            sink.write_str(if first_doc { "]" } else { "\n  ]" })?;
                        }
                    }

                    sink.write_str(if single { "\n]\n" } else { "\n}\n" })?;
                }
                DataFormat::Ndjson => {
                    let multi = targets.len() > 1;
                    for (t_idx, col) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(col),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        let coll = db.collection::<Document>(col);
                        let mut find = coll.find(filter_doc.clone());
                        if let Some(limit) = req.row_limit {
                            find = find.limit(limit as i64);
                        }
                        let mut cursor = find
                            .await
                            .map_err(|e| format!("Failed to export collection '{col}': {e}"))?;

                        while let Some(doc) = cursor
                            .try_next()
                            .await
                            .map_err(|e| format!("Cursor error exporting '{col}': {e}"))?
                        {
                            let val = bson_doc_to_json(&doc);
                            let line = if multi {
                                serde_json::to_string(
                                    &json!({ "_collection": col, "document": val }),
                                )
                            } else {
                                serde_json::to_string(&val)
                            }
                            .map_err(|e| format!("NDJSON serialize error: {e}"))?;
                            sink.write_str(&line)?;
                            sink.write_str("\n")?;
                            total_records += 1;

                            if total_records.is_multiple_of(500) {
                                ctx.check_cancelled()?;
                                ctx.emit(
                                    "exporting",
                                    Some(col),
                                    t_idx,
                                    targets_total,
                                    total_records,
                                    sink.bytes_written_approx(),
                                );
                            }
                        }
                    }
                }
                DataFormat::Csv => {
                    if !is_zip {
                        let col = &targets[0];
                        ctx.emit("exporting", Some(col), 0, 1, 0, 0);
                        let docs = self
                            .fetch_collection(&db, col, &filter_doc, req.row_limit, ctx)
                            .await?;
                        total_records = docs.len() as u64;
                        let csv_bytes = mongo_docs_to_csv_bytes(&docs)?;
                        std::io::Write::write_all(&mut sink, &csv_bytes)
                            .map_err(|e| format!("Failed to write CSV export: {e}"))?;
                    } else {
                        let mut zip = SimpleZipWriter::new(&mut sink);
                        for (t_idx, col) in targets.iter().enumerate() {
                            ctx.check_cancelled()?;
                            ctx.emit("exporting", Some(col), t_idx, targets_total, total_records, 0);
                            let docs = self
                                .fetch_collection(&db, col, &filter_doc, req.row_limit, ctx)
                                .await?;
                            total_records += docs.len() as u64;
                            let csv_bytes = mongo_docs_to_csv_bytes(&docs)?;
                            let entry_name = format!("{}.csv", safe_filename_part(col));
                            zip.add_file(&entry_name, &csv_bytes)?;
                        }
                        zip.finish()?;
                    }
                }
                DataFormat::Sql => unreachable!(),
            }

            Ok(total_records)
        }
        .await;

        match export_res {
            Ok(total_records) => {
                ctx.emit(
                    "finalizing",
                    None,
                    targets_total,
                    targets_total,
                    total_records,
                    sink.bytes_written_approx(),
                );
                let res = sink.finish(req.format, suggested_filename, total_records, warnings)?;
                ctx.emit(
                    "done",
                    None,
                    targets_total,
                    targets_total,
                    res.records_exported,
                    res.bytes_written,
                );
                Ok(res)
            }
            Err(e) => {
                sink.abort();
                if ctx.is_cancelled() {
                    ctx.emit("cancelled", None, 0, targets_total, 0, 0);
                }
                Err(e)
            }
        }
    }

    pub async fn import_data(&self, req: &ImportRequest, content: &str) -> Result<ImportResponse, String> {
        if req.format == DataFormat::Sql {
            return Err(
                "SQL import is not supported for MongoDB. Use JSON, NDJSON, or CSV.".to_string(),
            );
        }

        let started = Instant::now();
        let db_name = req
            .database
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.default_database.clone());
        let db = self.client.database(&db_name);

        let mut records_imported: u64 = 0;
        let mut statements_executed: u64 = 0;
        let mut warnings = Vec::new();

        match req.format {
            DataFormat::Json | DataFormat::Ndjson => {
                let is_ndjson = req.format == DataFormat::Ndjson;
                let records = parse_json_records(content, is_ndjson)?;

                // Multi-collection JSON object { "users": [...], "orders": [...] }
                if !is_ndjson && records.len() == 1 {
                    if let Some(obj) = records[0].as_object() {
                        let all_arrays = !obj.is_empty() && obj.values().all(|v| v.is_array());
                        if all_arrays && req.target.as_deref().unwrap_or("").trim().is_empty() {
                            for (cname, arr_val) in obj {
                                if let Some(arr) = arr_val.as_array() {
                                    let bdocs: Result<Vec<Document>, String> =
                                        arr.iter().map(json_to_bson_doc).collect();
                                    let bdocs = bdocs?;
                                    if !bdocs.is_empty() {
                                        let count = bdocs.len() as u64;
                                        db.collection::<Document>(cname)
                                            .insert_many(bdocs)
                                            .await
                                            .map_err(|e| {
                                                format!("MongoDB insertMany failed for {cname}: {e}")
                                            })?;
                                        records_imported += count;
                                        statements_executed += 1;
                                    }
                                }
                            }
                            return Ok(ImportResponse {
                                records_imported,
                                statements_executed,
                                warnings,
                                execution_time_ms: started.elapsed().as_millis() as u64,
                            });
                        }
                    }
                }

                let target = req
                    .target
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "Target collection name is required for JSON/NDJSON import".to_string()
                    })?;

                let bdocs: Result<Vec<Document>, String> =
                    records.iter().map(json_to_bson_doc).collect();
                let bdocs = bdocs?;
                if bdocs.is_empty() {
                    warnings.push("No documents found in input".to_string());
                } else {
                    let count = bdocs.len() as u64;
                    db.collection::<Document>(target)
                        .insert_many(bdocs)
                        .await
                        .map_err(|e| format!("MongoDB import failed for {target}: {e}"))?;
                    records_imported += count;
                    statements_executed += 1;
                }
            }
            DataFormat::Csv => {
                let target = req
                    .target
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "Target collection name is required for CSV import".to_string()
                    })?;
                let (headers, rows) = parse_csv(content)?;
                let mut bdocs = Vec::with_capacity(rows.len());
                for row in rows {
                    let mut d = Document::new();
                    for (i, h) in headers.iter().enumerate() {
                        let cell = row.get(i).cloned().unwrap_or_default();
                        d.insert(h.clone(), cell);
                    }
                    bdocs.push(d);
                }
                if !bdocs.is_empty() {
                    let count = bdocs.len() as u64;
                    db.collection::<Document>(target)
                        .insert_many(bdocs)
                        .await
                        .map_err(|e| format!("MongoDB CSV import failed: {e}"))?;
                    records_imported += count;
                    statements_executed += 1;
                }
            }
            DataFormat::Sql => unreachable!(),
        }

        Ok(ImportResponse {
            records_imported,
            statements_executed,
            warnings,
            execution_time_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn fetch_collection(
        &self,
        db: &mongodb::Database,
        collection: &str,
        filter: &Document,
        row_limit: Option<u64>,
        ctx: &ExportContext,
    ) -> Result<Vec<Value>, String> {
        let coll = db.collection::<Document>(collection);
        let mut find = coll.find(filter.clone());
        if let Some(limit) = row_limit {
            find = find.limit(limit as i64);
        }
        let mut cursor = find
            .await
            .map_err(|e| format!("Failed to export collection '{collection}': {e}"))?;
        let mut out = Vec::new();
        while let Some(doc) = cursor
            .try_next()
            .await
            .map_err(|e| format!("Cursor error exporting '{collection}': {e}"))?
        {
            out.push(bson_doc_to_json(&doc));
            if out.len() % 500 == 0 {
                ctx.check_cancelled()?;
            }
        }
        Ok(out)
    }
}

fn mongo_docs_to_csv_bytes(docs: &[Value]) -> Result<Vec<u8>, String> {
    let mut key_set = BTreeSet::new();
    for d in docs {
        if let Some(obj) = d.as_object() {
            for k in obj.keys() {
                key_set.insert(k.clone());
            }
        }
    }
    let columns: Vec<String> = key_set.into_iter().collect();
    let mut buf = Vec::new();
    {
        let mut wtr = csv::Writer::from_writer(&mut buf);
        if !columns.is_empty() {
            wtr.write_record(&columns)
                .map_err(|e| format!("CSV header error: {e}"))?;
            for d in docs {
                let record: Vec<String> = columns
                    .iter()
                    .map(|k| value_to_csv_cell(d.get(k).unwrap_or(&Value::Null)))
                    .collect();
                wtr.write_record(&record)
                    .map_err(|e| format!("CSV write error: {e}"))?;
            }
        }
        wtr.flush().map_err(|e| format!("CSV flush error: {e}"))?;
    }
    Ok(buf)
}

fn json_to_bson_doc(val: &Value) -> Result<Document, String> {
    bson::to_document(val).map_err(|e| format!("Failed to convert JSON to BSON document: {e}"))
}

fn bson_doc_to_json(doc: &Document) -> Value {
    Bson::Document(doc.clone()).into_relaxed_extjson()
}

/// Parses shell shorthand like `db.users.find({"age": {"$gt": 20}})` or `db.users.aggregate([...])`.
fn parse_mongo_shell_shorthand(input: &str) -> Result<Value, String> {
    let trimmed = input.trim().trim_end_matches(';');
    let rest = trimmed
        .strip_prefix("db.")
        .ok_or_else(|| {
            "MongoDB query must be a JSON object or start with 'db.<collection>.<action>(...)'"
                .to_string()
        })?;

    let dot_idx = rest
        .find('.')
        .ok_or_else(|| "Expected 'db.<collection>.<action>(...)'".to_string())?;
    let collection = &rest[..dot_idx];
    let after_dot = &rest[dot_idx + 1..];

    let paren_open = after_dot
        .find('(')
        .ok_or_else(|| "Expected '(' after action name".to_string())?;
    let paren_close = after_dot
        .rfind(')')
        .ok_or_else(|| "Expected closing ')'".to_string())?;

    let action = after_dot[..paren_open].trim();
    let arg_str = after_dot[paren_open + 1..paren_close].trim();

    match action {
        "find" | "count" | "countDocuments" => {
            let filter: Value = if arg_str.is_empty() {
                json!({})
            } else {
                serde_json::from_str(arg_str)
                    .map_err(|e| format!("Invalid JSON filter in {action}(): {e}"))?
            };
            Ok(json!({
                "collection": collection,
                "action": if action == "find" { "find" } else { "count" },
                "filter": filter
            }))
        }
        "aggregate" => {
            let pipeline: Value = serde_json::from_str(arg_str)
                .map_err(|e| format!("Invalid JSON pipeline in aggregate(): {e}"))?;
            Ok(json!({
                "collection": collection,
                "action": "aggregate",
                "pipeline": pipeline
            }))
        }
        "insertOne" => {
            let doc_val: Value = serde_json::from_str(arg_str)
                .map_err(|e| format!("Invalid JSON document in insertOne(): {e}"))?;
            Ok(json!({
                "collection": collection,
                "action": "insertOne",
                "document": doc_val
            }))
        }
        "insertMany" => {
            let docs_val: Value = serde_json::from_str(arg_str)
                .map_err(|e| format!("Invalid JSON array in insertMany(): {e}"))?;
            Ok(json!({
                "collection": collection,
                "action": "insertMany",
                "documents": docs_val
            }))
        }
        "deleteMany" => {
            let filter: Value = if arg_str.is_empty() {
                json!({})
            } else {
                serde_json::from_str(arg_str)
                    .map_err(|e| format!("Invalid JSON filter in deleteMany(): {e}"))?
            };
            Ok(json!({
                "collection": collection,
                "action": "deleteMany",
                "filter": filter
            }))
        }
        other => Err(format!(
            "Unsupported shell method '{other}'. Use JSON command syntax or find/count/aggregate/insertOne/insertMany/deleteMany."
        )),
    }
}
