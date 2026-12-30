use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures_util::{pin_mut, StreamExt};
use serde_json::{json, Map, Value};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Config, NoTls, Row};
use tokio_postgres_rustls::MakeRustlsConnect;
use uuid::Uuid;

use crate::db::export_io::{
    build_suggested_filename, safe_filename_part, ExportContext, ExportSink, SimpleZipWriter,
};
use crate::db::utils::{
    parse_csv, parse_json_records, quote_ident, split_sql_statements, sql_literal,
    value_to_csv_cell,
};
use crate::models::{
    ColumnInfo, ConnectionProfile, CreateDatabaseRequest, CreateTableRequest, DataFormat,
    DatabaseNode, DbEngine, DeleteRowRequest, DropDatabaseRequest, DropTableRequest, EntityNode,
    ExportRequest, ExportResponse, ImportRequest, ImportResponse, InsertRowRequest, QueryResult,
    ResultKind, SchemaOverview, TlsMode, UpdateRowRequest,
};
use crate::tls::build_rustls_config;

pub struct PostgresConnection {
    pub client: Arc<Client>,
    pub server_version: String,
    pub active_database: String,
    pub profile: ConnectionProfile,
}

impl PostgresConnection {
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, String> {
        Self::connect_with_db(profile, None).await
    }

    pub async fn connect_with_db(
        profile: &ConnectionProfile,
        db_override: Option<&str>,
    ) -> Result<Self, String> {
        let mut cfg = if let Some(uri) = profile
            .connection_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            uri.parse::<Config>()
                .map_err(|e| format!("Invalid PostgreSQL URI: {e}"))?
        } else {
            let mut c = Config::new();
            c.host(&profile.host);
            c.port(profile.port);
            if let Some(ref u) = profile.username {
                if !u.is_empty() {
                    c.user(u);
                }
            }
            if let Some(ref p) = profile.password {
                if !p.is_empty() {
                    c.password(p);
                }
            }
            if let Some(ref db) = profile.database {
                if !db.is_empty() {
                    c.dbname(db);
                }
            }
            c
        };
        if let Some(db) = db_override {
            cfg.dbname(db);
        }
        cfg.connect_timeout(std::time::Duration::from_secs(12));

        let client = match profile.tls_mode {
            TlsMode::Disable => {
                let (client, connection) = cfg
                    .connect(NoTls)
                    .await
                    .map_err(|e| format_pg_error("PostgreSQL connection failed", e))?;
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                client
            }
            TlsMode::Require | TlsMode::InsecureSkipVerify => {
                let rustls_cfg = build_rustls_config(profile.tls_mode)?;
                let tls = MakeRustlsConnect::new(rustls_cfg);
                let (client, connection) = cfg
                    .connect(tls)
                    .await
                    .map_err(|e| format_pg_error("PostgreSQL TLS connection failed", e))?;
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                client
            }
        };

        let ver_row = client
            .query_one("SELECT version(), current_database()", &[])
            .await
            .map_err(|e| format_pg_error("PostgreSQL handshake query failed", e))?;
        let server_version: String = ver_row.get(0);
        let active_database: String = ver_row.get(1);

        Ok(Self {
            client: Arc::new(client),
            server_version,
            active_database,
            profile: profile.clone(),
        })
    }

    pub async fn introspect(&self) -> Result<SchemaOverview, String> {
        // List user schemas and tables/views in the active database
        let rows = self
            .client
            .query(
                r#"
                SELECT
                    t.table_schema,
                    t.table_name,
                    t.table_type,
                    COALESCE(s.n_live_tup, 0)::BIGINT AS est_rows
                FROM information_schema.tables t
                LEFT JOIN pg_stat_user_tables s
                    ON s.schemaname = t.table_schema AND s.relname = t.table_name
                WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema')
                ORDER BY t.table_schema, t.table_name
                "#,
                &[],
            )
            .await
            .map_err(|e| format!("PostgreSQL schema introspection failed: {e}"))?;

        let col_rows = self
            .client
            .query(
                r#"
                SELECT
                    c.table_schema,
                    c.table_name,
                    c.column_name,
                    c.data_type,
                    c.is_nullable,
                    EXISTS (
                        SELECT 1
                        FROM information_schema.table_constraints tc
                        JOIN information_schema.key_column_usage kcu
                          ON tc.constraint_name = kcu.constraint_name
                         AND tc.table_schema = kcu.table_schema
                        WHERE tc.constraint_type = 'PRIMARY KEY'
                          AND tc.table_schema = c.table_schema
                          AND tc.table_name = c.table_name
                          AND kcu.column_name = c.column_name
                    ) AS is_pk
                FROM information_schema.columns c
                WHERE c.table_schema NOT IN ('pg_catalog', 'information_schema')
                ORDER BY c.table_schema, c.table_name, c.ordinal_position
                "#,
                &[],
            )
            .await
            .map_err(|e| format!("PostgreSQL column introspection failed: {e}"))?;

        let mut col_map: std::collections::HashMap<(String, String), Vec<ColumnInfo>> =
            std::collections::HashMap::new();
        for r in col_rows {
            let schema: String = r.get(0);
            let table: String = r.get(1);
            let col = ColumnInfo {
                name: r.get(2),
                data_type: r.get(3),
                nullable: r.get::<_, String>(4) == "YES",
                is_primary_key: r.get(5),
            };
            col_map.entry((schema, table)).or_default().push(col);
        }

        let mut schema_map: std::collections::BTreeMap<String, Vec<EntityNode>> =
            std::collections::BTreeMap::new();
        for r in rows {
            let schema: String = r.get(0);
            let table: String = r.get(1);
            let ttype: String = r.get(2);
            let est_rows: i64 = r.get(3);
            let columns = col_map
                .remove(&(schema.clone(), table.clone()))
                .unwrap_or_default();
            let entity_type = if ttype.contains("VIEW") {
                "view"
            } else {
                "table"
            };
            schema_map.entry(schema).or_default().push(EntityNode {
                name: table,
                entity_type: entity_type.to_string(),
                row_count: Some(est_rows),
                detail: None,
                columns,
            });
        }

        let databases = if schema_map.is_empty() {
            vec![DatabaseNode {
                name: self.active_database.clone(),
                entities: Vec::new(),
            }]
        } else {
            schema_map
                .into_iter()
                .map(|(schema_name, entities)| DatabaseNode {
                    name: format!("{}.{}", self.active_database, schema_name),
                    entities,
                })
                .collect()
        };

        let server_databases: Vec<String> = self
            .client
            .query(
                "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname",
                &[],
            )
            .await
            .map(|rows| rows.into_iter().map(|r| r.get::<_, String>(0)).collect())
            .unwrap_or_else(|_| vec![self.active_database.clone()]);

        Ok(SchemaOverview {
            engine: DbEngine::Postgres,
            databases,
            server_databases,
        })
    }

    pub async fn create_database(&self, req: &CreateDatabaseRequest) -> Result<String, String> {
        let name = req.database_name.trim();
        if name.is_empty() {
            return Err("Database name cannot be empty".to_string());
        }
        let sql = format!("CREATE DATABASE {}", quote_ident(name, false));
        self.client
            .batch_execute(&sql)
            .await
            .map_err(|e| format_pg_error("PostgreSQL CREATE DATABASE failed", e))?;
        Ok(format!("Created PostgreSQL database '{name}'"))
    }

    pub async fn drop_database(
        &self,
        req: &DropDatabaseRequest,
    ) -> Result<(String, Option<PostgresConnection>), String> {
        let name = req.database_name.trim();
        if name.is_empty() {
            return Err("Database name cannot be empty".to_string());
        }

        let dropping_active = name == self.active_database;
        let mut replacement_conn: Option<PostgresConnection> = None;

        // PostgreSQL cannot DROP the currently open database, so connect to a maintenance DB first
        let target_client: Arc<Client> = if dropping_active {
            let maint_db = if name == "postgres" {
                "template1"
            } else {
                "postgres"
            };
            let maint = Self::connect_with_db(&self.profile, Some(maint_db))
                .await
                .map_err(|e| {
                    format!(
                        "Cannot drop active database '{name}': failed to switch to maintenance database '{maint_db}' ({e})"
                    )
                })?;
            let c = maint.client.clone();
            replacement_conn = Some(maint);
            c
        } else {
            self.client.clone()
        };

        // Terminate active sessions on the target DB when force is enabled or dropping our own active DB
        if req.force || dropping_active {
            let _ = target_client
                .query(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()",
                    &[&name],
                )
                .await;
        }

        let drop_sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(name, false));
        if let Err(first_err) = target_client.batch_execute(&drop_sql).await {
            if req.force || dropping_active {
                let force_sql = format!(
                    "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                    quote_ident(name, false)
                );
                target_client
                    .batch_execute(&force_sql)
                    .await
                    .map_err(|e| format_pg_error("PostgreSQL DROP DATABASE failed", e))?;
            } else {
                return Err(format_pg_error("PostgreSQL DROP DATABASE failed", first_err));
            }
        }

        let msg = if let Some(ref repl) = replacement_conn {
            format!(
                "Dropped PostgreSQL database '{name}' (switched active session to '{}')",
                repl.active_database
            )
        } else {
            format!("Dropped PostgreSQL database '{name}'")
        };

        Ok((msg, replacement_conn))
    }

    pub async fn create_table(&self, req: &CreateTableRequest) -> Result<String, String> {
        let table = req.table_name.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        if req.columns.is_empty() {
            return Err("At least one column is required to create a table".to_string());
        }
        let schema = req
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("public");
        let qualified = format!("{}.{}", quote_ident(schema, false), quote_ident(table, false));

        let mut defs = Vec::new();
        let mut pk_cols = Vec::new();
        for col in &req.columns {
            let cname = col.name.trim();
            let ctype = col.data_type.trim();
            if cname.is_empty() || ctype.is_empty() {
                return Err("Every column must have a name and data type".to_string());
            }
            let mut def = format!("{} {}", quote_ident(cname, false), ctype);
            if !col.nullable {
                def.push_str(" NOT NULL");
            }
            if let Some(ref d) = col.default_value {
                if !d.trim().is_empty() {
                    def.push_str(&format!(" DEFAULT {}", d.trim()));
                }
            }
            defs.push(def);
            if col.primary_key {
                pk_cols.push(quote_ident(cname, false));
            }
        }
        if !pk_cols.is_empty() {
            defs.push(format!("PRIMARY KEY ({})", pk_cols.join(", ")));
        }

        let if_not = if req.if_not_exists { "IF NOT EXISTS " } else { "" };
        let sql = format!("CREATE TABLE {if_not}{qualified} (\n  {}\n)", defs.join(",\n  "));
        self.client
            .execute(&sql, &[])
            .await
            .map_err(|e| format_pg_error("PostgreSQL CREATE TABLE failed", e))?;
        Ok(format!("Created table '{schema}.{table}'"))
    }

    pub async fn drop_table(&self, req: &DropTableRequest) -> Result<String, String> {
        let table = req.table_name.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        let schema = req
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("public");
        let qualified = format!("{}.{}", quote_ident(schema, false), quote_ident(table, false));
        let kind = if req.entity_type.as_deref() == Some("view") {
            "VIEW"
        } else {
            "TABLE"
        };
        let cascade = if req.cascade { " CASCADE" } else { "" };
        let sql = format!("DROP {kind} IF EXISTS {qualified}{cascade}");
        self.client
            .execute(&sql, &[])
            .await
            .map_err(|e| format_pg_error(&format!("PostgreSQL DROP {kind} failed"), e))?;
        Ok(format!("Dropped {kind} '{schema}.{table}'"))
    }

    pub async fn insert_row(&self, req: &InsertRowRequest) -> Result<String, String> {
        let table = req.table.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        let schema = req
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("public");
        let qualified = format!("{}.{}", quote_ident(schema, false), quote_ident(table, false));

        let sql = if req.values.is_empty() {
            format!("INSERT INTO {qualified} DEFAULT VALUES")
        } else {
            let cols = req
                .values
                .keys()
                .map(|k| quote_ident(k, false))
                .collect::<Vec<_>>()
                .join(", ");
            let vals = req
                .values
                .values()
                .map(|v| sql_literal(v, false))
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {qualified} ({cols}) VALUES ({vals})")
        };

        let affected = self
            .client
            .execute(&sql, &[])
            .await
            .map_err(|e| format_pg_error("PostgreSQL INSERT failed", e))?;
        Ok(format!("Inserted {affected} row into '{schema}.{table}'"))
    }

    pub async fn update_row(&self, req: &UpdateRowRequest) -> Result<String, String> {
        let table = req.table.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        if req.new_values.is_empty() {
            return Err("No modified columns to update".to_string());
        }
        if req.match_values.is_empty() {
            return Err("Cannot update row safely without identifying column values".to_string());
        }
        let schema = req
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("public");
        let qualified = format!("{}.{}", quote_ident(schema, false), quote_ident(table, false));

        let set_clause = req
            .new_values
            .iter()
            .map(|(k, v)| format!("{} = {}", quote_ident(k, false), sql_literal(v, false)))
            .collect::<Vec<_>>()
            .join(", ");
        let where_clause = build_sql_where_clause(&req.match_values, false);

        let sql = format!(
            "UPDATE {qualified} SET {set_clause} WHERE ctid = (SELECT ctid FROM {qualified} WHERE {where_clause} LIMIT 1)"
        );
        let affected = self
            .client
            .execute(&sql, &[])
            .await
            .map_err(|e| format_pg_error("PostgreSQL UPDATE failed", e))?;
        Ok(format!("Updated {affected} row(s) in '{schema}.{table}'"))
    }

    pub async fn delete_row(&self, req: &DeleteRowRequest) -> Result<String, String> {
        let table = req.table.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        if req.match_values.is_empty() {
            return Err("Cannot delete row safely without identifying column values".to_string());
        }
        let schema = req
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("public");
        let qualified = format!("{}.{}", quote_ident(schema, false), quote_ident(table, false));
        let where_clause = build_sql_where_clause(&req.match_values, false);

        let sql = format!(
            "DELETE FROM {qualified} WHERE ctid = (SELECT ctid FROM {qualified} WHERE {where_clause} LIMIT 1)"
        );
        let affected = self
            .client
            .execute(&sql, &[])
            .await
            .map_err(|e| format_pg_error("PostgreSQL DELETE failed", e))?;
        Ok(format!("Deleted {affected} row(s) from '{schema}.{table}'"))
    }

    pub async fn execute_query(&self, query: &str) -> Result<QueryResult, String> {
        let started = Instant::now();
        let statements = split_sql_statements(query);
        if statements.is_empty() {
            return Err("Query is empty".to_string());
        }

        // Execute all leading statements, return the result of the final statement
        let last_idx = statements.len() - 1;
        let mut total_affected: u64 = 0;

        for (idx, stmt) in statements.iter().enumerate() {
            if idx < last_idx {
                let affected = self
                    .client
                    .execute(stmt, &[])
                    .await
                    .map_err(|e| {
                        format_pg_error(&format!("PostgreSQL error in statement {}", idx + 1), e)
                    })?;
                total_affected += affected;
            } else {
                let prepared = self
                    .client
                    .prepare(stmt)
                    .await
                    .map_err(|e| format_pg_error("PostgreSQL query error", e))?;

                if !prepared.columns().is_empty() {
                    let columns: Vec<String> = prepared
                        .columns()
                        .iter()
                        .map(|c| c.name().to_string())
                        .collect();
                    let pg_rows = self
                        .client
                        .query(&prepared, &[])
                        .await
                        .map_err(|e| format_pg_error("PostgreSQL query error", e))?;
                    let rows: Vec<Vec<Value>> = pg_rows.iter().map(pg_row_to_values).collect();
                    let count = rows.len();
                    return Ok(QueryResult {
                        kind: ResultKind::Table,
                        columns,
                        rows,
                        documents: Vec::new(),
                        affected_rows: None,
                        execution_time_ms: started.elapsed().as_millis() as u64,
                        message: Some(format!("Returned {count} row(s)")),
                    });
                } else {
                    let affected = self
                        .client
                        .execute(&prepared, &[])
                        .await
                        .map_err(|e| format_pg_error("PostgreSQL execution error", e))?;
                    total_affected += affected;
                    return Ok(QueryResult {
                        kind: ResultKind::CommandOutput,
                        columns: Vec::new(),
                        rows: Vec::new(),
                        documents: Vec::new(),
                        affected_rows: Some(total_affected),
                        execution_time_ms: started.elapsed().as_millis() as u64,
                        message: Some(format!(
                            "Executed {} statement(s). Affected rows: {total_affected}",
                            statements.len()
                        )),
                    });
                }
            }
        }

        unreachable!()
    }

    pub async fn export_data(
        &self,
        req: &ExportRequest,
        ctx: &ExportContext,
    ) -> Result<ExportResponse, String> {
        if let Some(ref db) = req.database {
            let trimmed = db.trim();
            if !trimmed.is_empty() && trimmed != self.active_database {
                let temp = PostgresConnection::connect_with_db(&self.profile, Some(trimmed)).await?;
                return temp.export_data_inner(req, ctx).await;
            }
        }
        self.export_data_inner(req, ctx).await
    }

    async fn export_data_inner(
        &self,
        req: &ExportRequest,
        ctx: &ExportContext,
    ) -> Result<ExportResponse, String> {
        ctx.check_cancelled()?;

        let targets = if req.targets.is_empty() {
            let rows = self
                .client
                .query(
                    "SELECT table_schema, table_name FROM information_schema.tables \
                     WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
                     AND table_type = 'BASE TABLE' ORDER BY table_schema, table_name",
                    &[],
                )
                .await
                .map_err(|e| format_pg_error("Failed to list tables", e))?;
            rows.into_iter()
                .map(|r| format!("{}.{}", r.get::<_, String>(0), r.get::<_, String>(1)))
                .collect::<Vec<_>>()
        } else {
            req.targets.clone()
        };

        let targets_total = targets.len();
        ctx.emit("preparing", None, 0, targets_total, 0, 0);

        if targets.is_empty() {
            return Err("No tables found to export".to_string());
        }

        let is_zip = req.format == DataFormat::Csv && targets.len() > 1;
        let suggested_filename = build_suggested_filename(
            &self.active_database,
            &targets,
            req.format,
            is_zip,
            req.compress,
        );
        let mut sink = ExportSink::create(req.output_path.as_deref(), req.compress, is_zip)?;
        let warnings = Vec::new();
        let batch_size = req.batch_size.unwrap_or(500).clamp(1, 5000);

        let export_res: Result<u64, String> = async {
            let mut total_records: u64 = 0;

            match req.format {
                DataFormat::Sql => {
                    sink.write_str(&format!(
                        "-- Jadey Workbench PostgreSQL Export\n-- Database: {}\n-- Generated: {}\n\n",
                        self.active_database,
                        Utc::now().to_rfc3339()
                    ))?;
                    if req.wrap_in_transaction {
                        sink.write_str("BEGIN;\n")?;
                    }
                    let disable_fk = targets.len() > 1 && req.include_data;
                    if disable_fk {
                        sink.write_str("SET session_replication_role = 'replica';\n\n")?;
                    }

                    let mut created_schemas: HashSet<String> = HashSet::new();
                    let mut deferred_fks: Vec<String> = Vec::new();
                    let mut deferred_indexes: Vec<String> = Vec::new();
                    let mut sequence_resets: Vec<String> = Vec::new();

                    for (t_idx, target) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(target),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        let (schema, table) = split_schema_table(target);
                        let qualified = format!(
                            "{}.{}",
                            quote_ident(&schema, false),
                            quote_ident(&table, false)
                        );

                        if req.include_schema && schema != "public" && created_schemas.insert(schema.clone()) {
                            sink.write_str(&format!(
                                "CREATE SCHEMA IF NOT EXISTS {};\n\n",
                                quote_ident(&schema, false)
                            ))?;
                        }

                        if req.drop_table {
                            sink.write_str(&format!("DROP TABLE IF EXISTS {qualified} CASCADE;\n"))?;
                        }

                        if req.include_schema {
                            let ddl = self.generate_create_table_ddl(&schema, &table).await?;
                            sink.write_str(&ddl.create_table)?;
                            sink.write_str("\n\n")?;
                            deferred_fks.extend(ddl.foreign_keys);
                            deferred_indexes.extend(ddl.indexes);
                            sequence_resets.extend(ddl.sequence_resets);
                        }

                        if req.include_data {
                            let (cols, query_sql) = self
                                .build_export_select_query(
                                    &schema,
                                    &table,
                                    req.where_clause.as_deref(),
                                    req.row_limit,
                                )
                                .await?;
                            let col_list = cols
                                .iter()
                                .map(|c| quote_ident(c, false))
                                .collect::<Vec<_>>()
                                .join(", ");

                            let stream = self
                                .client
                                .query_raw(&query_sql, std::iter::empty::<&(dyn ToSql + Sync)>())
                                .await
                                .map_err(|e| {
                                    format_pg_error(&format!("Export query failed for {target}"), e)
                                })?;
                            pin_mut!(stream);

                            let mut batch: Vec<String> = Vec::with_capacity(batch_size);
                            while let Some(row_res) = stream.next().await {
                                let row = row_res.map_err(|e| {
                                    format_pg_error(&format!("Row stream error for {target}"), e)
                                })?;
                                let vals = pg_row_to_values(&row);
                                let val_list = vals
                                    .iter()
                                    .map(|v| sql_literal(v, false))
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                batch.push(format!("  ({val_list})"));
                                total_records += 1;

                                if batch.len() >= batch_size {
                                    ctx.check_cancelled()?;
                                    sink.write_str(&format!(
                                        "INSERT INTO {qualified} ({col_list}) VALUES\n{};\n",
                                        batch.join(",\n")
                                    ))?;
                                    batch.clear();
                                    ctx.emit(
                                        "exporting",
                                        Some(target),
                                        t_idx,
                                        targets_total,
                                        total_records,
                                        sink.bytes_written_approx(),
                                    );
                                }
                            }
                            if !batch.is_empty() {
                                sink.write_str(&format!(
                                    "INSERT INTO {qualified} ({col_list}) VALUES\n{};\n",
                                    batch.join(",\n")
                                ))?;
                            }
                            sink.write_str("\n")?;
                        }
                    }

                    if !deferred_fks.is_empty() {
                        sink.write_str("-- Foreign Key Constraints\n")?;
                        for fk in &deferred_fks {
                            sink.write_str(fk)?;
                            sink.write_str("\n")?;
                        }
                        sink.write_str("\n")?;
                    }

                    if !deferred_indexes.is_empty() {
                        sink.write_str("-- Indexes\n")?;
                        for idx_sql in &deferred_indexes {
                            sink.write_str(idx_sql)?;
                            sink.write_str(";\n")?;
                        }
                        sink.write_str("\n")?;
                    }

                    if req.include_data && !sequence_resets.is_empty() {
                        sink.write_str("-- Reset Sequences\n")?;
                        for reset in &sequence_resets {
                            sink.write_str(reset)?;
                            sink.write_str("\n")?;
                        }
                        sink.write_str("\n")?;
                    }

                    if disable_fk {
                        sink.write_str("SET session_replication_role = 'origin';\n")?;
                    }
                    if req.wrap_in_transaction {
                        sink.write_str("COMMIT;\n")?;
                    }
                }
                DataFormat::Json => {
                    let single = targets.len() == 1;
                    sink.write_str(if single { "[\n" } else { "{\n" })?;

                    for (t_idx, target) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(target),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        if !single {
                            if t_idx > 0 {
                                sink.write_str(",\n")?;
                            }
                            let key_json = serde_json::to_string(target)
                                .map_err(|e| format!("JSON key error: {e}"))?;
                            sink.write_str(&format!("  {key_json}: [\n"))?;
                        }

                        let (schema, table) = split_schema_table(target);
                        let (cols, query_sql) = self
                            .build_export_select_query(
                                &schema,
                                &table,
                                req.where_clause.as_deref(),
                                req.row_limit,
                            )
                            .await?;

                        let stream = self
                            .client
                            .query_raw(&query_sql, std::iter::empty::<&(dyn ToSql + Sync)>())
                            .await
                            .map_err(|e| {
                                format_pg_error(&format!("Export query failed for {target}"), e)
                            })?;
                        pin_mut!(stream);

                        let indent = if single { "  " } else { "    " };
                        let mut first_row = true;
                        while let Some(row_res) = stream.next().await {
                            let row = row_res.map_err(|e| {
                                format_pg_error(&format!("Row stream error for {target}"), e)
                            })?;
                            if !first_row {
                                sink.write_str(",\n")?;
                            }
                            first_row = false;
                            let obj = pg_row_to_object(&cols, &row);
                            let line = serde_json::to_string(&obj)
                                .map_err(|e| format!("JSON serialize error: {e}"))?;
                            sink.write_str(indent)?;
                            sink.write_str(&line)?;
                            total_records += 1;

                            if total_records.is_multiple_of(500) {
                                ctx.check_cancelled()?;
                                ctx.emit(
                                    "exporting",
                                    Some(target),
                                    t_idx,
                                    targets_total,
                                    total_records,
                                    sink.bytes_written_approx(),
                                );
                            }
                        }

                        if !single {
                            sink.write_str(if first_row { "]" } else { "\n  ]" })?;
                        }
                    }

                    sink.write_str(if single { "\n]\n" } else { "\n}\n" })?;
                }
                DataFormat::Ndjson => {
                    let multi = targets.len() > 1;
                    for (t_idx, target) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(target),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        let (schema, table) = split_schema_table(target);
                        let (cols, query_sql) = self
                            .build_export_select_query(
                                &schema,
                                &table,
                                req.where_clause.as_deref(),
                                req.row_limit,
                            )
                            .await?;

                        let stream = self
                            .client
                            .query_raw(&query_sql, std::iter::empty::<&(dyn ToSql + Sync)>())
                            .await
                            .map_err(|e| {
                                format_pg_error(&format!("Export query failed for {target}"), e)
                            })?;
                        pin_mut!(stream);

                        while let Some(row_res) = stream.next().await {
                            let row = row_res.map_err(|e| {
                                format_pg_error(&format!("Row stream error for {target}"), e)
                            })?;
                            let obj = pg_row_to_object(&cols, &row);
                            let line = if multi {
                                serde_json::to_string(&json!({ "_table": target, "data": obj }))
                            } else {
                                serde_json::to_string(&obj)
                            }
                            .map_err(|e| format!("NDJSON serialize error: {e}"))?;
                            sink.write_str(&line)?;
                            sink.write_str("\n")?;
                            total_records += 1;

                            if total_records.is_multiple_of(500) {
                                ctx.check_cancelled()?;
                                ctx.emit(
                                    "exporting",
                                    Some(target),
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
                        let target = &targets[0];
                        ctx.emit("exporting", Some(target), 0, 1, 0, 0);
                        let (schema, table) = split_schema_table(target);
                        let (cols, query_sql) = self
                            .build_export_select_query(
                                &schema,
                                &table,
                                req.where_clause.as_deref(),
                                req.row_limit,
                            )
                            .await?;

                        let stream = self
                            .client
                            .query_raw(&query_sql, std::iter::empty::<&(dyn ToSql + Sync)>())
                            .await
                            .map_err(|e| {
                                format_pg_error(&format!("Export query failed for {target}"), e)
                            })?;
                        pin_mut!(stream);

                        let mut wtr = csv::Writer::from_writer(&mut sink);
                        wtr.write_record(&cols)
                            .map_err(|e| format!("CSV header error: {e}"))?;
                        while let Some(row_res) = stream.next().await {
                            let row = row_res.map_err(|e| {
                                format_pg_error(&format!("Row stream error for {target}"), e)
                            })?;
                            let vals = pg_row_to_values(&row);
                            let record: Vec<String> = vals.iter().map(value_to_csv_cell).collect();
                            wtr.write_record(&record)
                                .map_err(|e| format!("CSV write error: {e}"))?;
                            total_records += 1;
                            if total_records.is_multiple_of(500) {
                                ctx.check_cancelled()?;
                                wtr.flush().map_err(|e| format!("CSV flush error: {e}"))?;
                                ctx.emit(
                                    "exporting",
                                    Some(target),
                                    0,
                                    1,
                                    total_records,
                                    wtr.get_ref().bytes_written_approx(),
                                );
                            }
                        }
                        wtr.flush().map_err(|e| format!("CSV flush error: {e}"))?;
                    } else {
                        let mut zip = SimpleZipWriter::new(&mut sink);
                        for (t_idx, target) in targets.iter().enumerate() {
                            ctx.check_cancelled()?;
                            ctx.emit("exporting", Some(target), t_idx, targets_total, total_records, 0);

                            let (schema, table) = split_schema_table(target);
                            let (cols, query_sql) = self
                                .build_export_select_query(
                                    &schema,
                                    &table,
                                    req.where_clause.as_deref(),
                                    req.row_limit,
                                )
                                .await?;

                            let stream = self
                                .client
                                .query_raw(&query_sql, std::iter::empty::<&(dyn ToSql + Sync)>())
                                .await
                                .map_err(|e| {
                                    format_pg_error(&format!("Export query failed for {target}"), e)
                                })?;
                            pin_mut!(stream);

                            let mut csv_buf = Vec::new();
                            {
                                let mut wtr = csv::Writer::from_writer(&mut csv_buf);
                                wtr.write_record(&cols)
                                    .map_err(|e| format!("CSV header error: {e}"))?;
                                while let Some(row_res) = stream.next().await {
                                    let row = row_res.map_err(|e| {
                                        format_pg_error(
                                            &format!("Row stream error for {target}"),
                                            e,
                                        )
                                    })?;
                                    let vals = pg_row_to_values(&row);
                                    let record: Vec<String> =
                                        vals.iter().map(value_to_csv_cell).collect();
                                    wtr.write_record(&record)
                                        .map_err(|e| format!("CSV write error: {e}"))?;
                                    total_records += 1;
                                    if total_records.is_multiple_of(500) {
                                        ctx.check_cancelled()?;
                                    }
                                }
                                wtr.flush().map_err(|e| format!("CSV flush error: {e}"))?;
                            }

                            let entry_name = format!("{}.csv", safe_filename_part(target));
                            zip.add_file(&entry_name, &csv_buf)?;
                        }
                        zip.finish()?;
                    }
                }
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
        let started = Instant::now();
        let mut records_imported: u64 = 0;
        let mut statements_executed: u64 = 0;
        let mut warnings = Vec::new();

        match req.format {
            DataFormat::Sql => {
                let statements = split_sql_statements(content);
                for stmt in statements {
                    let affected = self
                        .client
                        .execute(&stmt, &[])
                        .await
                        .map_err(|e| format!("SQL import failed on statement: {e}"))?;
                    statements_executed += 1;
                    records_imported += affected;
                }
            }
            DataFormat::Csv => {
                let target = req
                    .target
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Target table name is required for CSV import".to_string())?;
                let (schema, table) = split_schema_table(target);
                let qualified = format!(
                    "{}.{}",
                    quote_ident(&schema, false),
                    quote_ident(&table, false)
                );
                let (headers, rows) = parse_csv(content)?;

                if req.create_if_missing {
                    let cols_ddl = headers
                        .iter()
                        .map(|h| format!("{} TEXT", quote_ident(h, false)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let create_sql = format!("CREATE TABLE IF NOT EXISTS {qualified} ({cols_ddl})");
                    self.client
                        .execute(&create_sql, &[])
                        .await
                        .map_err(|e| format!("Failed to create target table: {e}"))?;
                    statements_executed += 1;
                }

                let col_list = headers
                    .iter()
                    .map(|h| quote_ident(h, false))
                    .collect::<Vec<_>>()
                    .join(", ");
                for row in rows {
                    let val_list = headers
                        .iter()
                        .enumerate()
                        .map(|(i, _)| {
                            let cell = row.get(i).map(String::as_str).unwrap_or("");
                            if cell.is_empty() {
                                "NULL".to_string()
                            } else {
                                sql_literal(&Value::String(cell.to_string()), false)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    let sql = format!("INSERT INTO {qualified} ({col_list}) VALUES ({val_list})");
                    self.client
                        .execute(&sql, &[])
                        .await
                        .map_err(|e| format!("CSV row insert failed: {e}"))?;
                    records_imported += 1;
                    statements_executed += 1;
                }
            }
            DataFormat::Json | DataFormat::Ndjson => {
                let is_ndjson = req.format == DataFormat::Ndjson;
                let records = parse_json_records(content, is_ndjson)?;

                // Support multi-table JSON object { "public.users": [ ... ], ... }
                if !is_ndjson && records.len() == 1 {
                    if let Some(obj) = records[0].as_object() {
                        let all_arrays = !obj.is_empty() && obj.values().all(|v| v.is_array());
                        if all_arrays && req.target.as_deref().unwrap_or("").trim().is_empty() {
                            for (tbl_name, arr_val) in obj {
                                if let Some(arr) = arr_val.as_array() {
                                    let (ins, stmts) = self
                                        .insert_json_objects(tbl_name, arr, req.create_if_missing)
                                        .await?;
                                    records_imported += ins;
                                    statements_executed += stmts;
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
                        "Target table name is required for JSON/NDJSON array import".to_string()
                    })?;
                let (ins, stmts) = self
                    .insert_json_objects(target, &records, req.create_if_missing)
                    .await?;
                records_imported += ins;
                statements_executed += stmts;
                if records.is_empty() {
                    warnings.push("No JSON records found in input".to_string());
                }
            }
        }

        Ok(ImportResponse {
            records_imported,
            statements_executed,
            warnings,
            execution_time_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn insert_json_objects(
        &self,
        target: &str,
        records: &[Value],
        create_if_missing: bool,
    ) -> Result<(u64, u64), String> {
        if records.is_empty() {
            return Ok((0, 0));
        }
        let (schema, table) = split_schema_table(target);
        let qualified = format!(
            "{}.{}",
            quote_ident(&schema, false),
            quote_ident(&table, false)
        );
        let mut stmts = 0;

        if create_if_missing {
            if let Some(first_obj) = records.iter().find_map(|v| v.as_object()) {
                let cols_ddl = first_obj
                    .keys()
                    .map(|k| format!("{} TEXT", quote_ident(k, false)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let create_sql = format!("CREATE TABLE IF NOT EXISTS {qualified} ({cols_ddl})");
                self.client
                    .execute(&create_sql, &[])
                    .await
                    .map_err(|e| format!("Failed to create table {target}: {e}"))?;
                stmts += 1;
            }
        }

        let mut inserted = 0;
        for rec in records {
            let obj = rec
                .as_object()
                .ok_or_else(|| "Each JSON record must be an object".to_string())?;
            if obj.is_empty() {
                continue;
            }
            let cols = obj
                .keys()
                .map(|k| quote_ident(k, false))
                .collect::<Vec<_>>()
                .join(", ");
            let vals = obj
                .values()
                .map(|v| sql_literal(v, false))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("INSERT INTO {qualified} ({cols}) VALUES ({vals})");
            self.client
                .execute(&sql, &[])
                .await
                .map_err(|e| format!("JSON insert failed for {target}: {e}"))?;
            inserted += 1;
            stmts += 1;
        }
        Ok((inserted, stmts))
    }

    async fn build_export_select_query(
        &self,
        schema: &str,
        table: &str,
        where_clause: Option<&str>,
        row_limit: Option<u64>,
    ) -> Result<(Vec<String>, String), String> {
        let qualified = format!(
            "{}.{}",
            quote_ident(schema, false),
            quote_ident(table, false)
        );
        let probe = self
            .client
            .prepare(&format!("SELECT * FROM {qualified} LIMIT 0"))
            .await
            .map_err(|e| {
                format_pg_error(&format!("Failed to inspect columns for {schema}.{table}"), e)
            })?;

        let mut cols = Vec::with_capacity(probe.columns().len());
        let mut select_exprs = Vec::with_capacity(probe.columns().len());
        for col in probe.columns() {
            let name = col.name().to_string();
            let qcol = quote_ident(&name, false);
            if pg_type_is_natively_decoded(col.type_()) {
                select_exprs.push(qcol);
            } else {
                // Cast NUMERIC, arrays, enums, INET, INTERVAL, custom types, etc. to ::text
                // so tokio-postgres never silently drops them as NULL.
                select_exprs.push(format!("{qcol}::text AS {qcol}"));
            }
            cols.push(name);
        }

        let mut sql = format!("SELECT {} FROM {qualified}", select_exprs.join(", "));
        if let Some(w) = where_clause.map(str::trim).filter(|s| !s.is_empty()) {
            sql.push_str(&format!(" WHERE {w}"));
        }
        if let Some(limit) = row_limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }
        Ok((cols, sql))
    }

    async fn generate_create_table_ddl(
        &self,
        schema: &str,
        table: &str,
    ) -> Result<PgTableDdl, String> {
        let qualified = format!(
            "{}.{}",
            quote_ident(schema, false),
            quote_ident(table, false)
        );

        let col_rows = self
            .client
            .query(
                r#"
                SELECT
                    a.attname,
                    pg_catalog.format_type(a.atttypid, a.atttypmod) AS formatted_type,
                    a.attnotnull,
                    pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_expr,
                    a.attidentity::text
                FROM pg_catalog.pg_attribute a
                JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                WHERE n.nspname = $1
                  AND c.relname = $2
                  AND a.attnum > 0
                  AND NOT a.attisdropped
                ORDER BY a.attnum
                "#,
                &[&schema, &table],
            )
            .await
            .map_err(|e| format_pg_error("Failed to inspect columns for DDL", e))?;

        let mut items = Vec::new();
        let mut sequence_resets = Vec::new();
        for r in col_rows {
            let name: String = r.get(0);
            let dtype: String = r.get(1);
            let not_null: bool = r.get(2);
            let default_val: Option<String> = r.get(3);
            let identity: String = r.get(4);

            let mut def = format!("  {} {}", quote_ident(&name, false), dtype);
            if identity == "a" {
                def.push_str(" GENERATED ALWAYS AS IDENTITY");
            } else if identity == "d" {
                def.push_str(" GENERATED BY DEFAULT AS IDENTITY");
            } else if let Some(ref d) = default_val {
                def.push_str(&format!(" DEFAULT {d}"));
            }
            if not_null {
                def.push_str(" NOT NULL");
            }
            items.push(def);

            let uses_seq = identity == "a"
                || identity == "d"
                || default_val
                    .as_deref()
                    .map(|d| d.contains("nextval("))
                    .unwrap_or(false);
            if uses_seq {
                let qcol = quote_ident(&name, false);
                let escaped_rel = format!("{}.{}", schema.replace('\'', "''"), table.replace('\'', "''"));
                let escaped_col = name.replace('\'', "''");
                sequence_resets.push(format!(
                    "SELECT setval(pg_get_serial_sequence('{escaped_rel}', '{escaped_col}'), COALESCE((SELECT MAX({qcol}) FROM {qualified}), 1), true);"
                ));
            }
        }

        // Table constraints (PRIMARY KEY, UNIQUE, CHECK inline; FOREIGN KEY deferred so table order never fails)
        let constraint_rows = self
            .client
            .query(
                r#"
                SELECT con.conname, con.contype::text, pg_catalog.pg_get_constraintdef(con.oid, true)
                FROM pg_catalog.pg_constraint con
                JOIN pg_catalog.pg_class c ON c.oid = con.conrelid
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = $1 AND c.relname = $2
                ORDER BY
                    CASE con.contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'c' THEN 2 ELSE 3 END,
                    con.conname
                "#,
                &[&schema, &table],
            )
            .await
            .map_err(|e| format_pg_error("Failed to inspect constraints for DDL", e))?;

        let mut foreign_keys = Vec::new();
        for r in constraint_rows {
            let conname: String = r.get(0);
            let contype: String = r.get(1);
            let condef: String = r.get(2);
            if contype == "f" {
                foreign_keys.push(format!(
                    "ALTER TABLE ONLY {qualified} ADD CONSTRAINT {} {condef};",
                    quote_ident(&conname, false)
                ));
            } else if matches!(contype.as_str(), "p" | "u" | "c") {
                items.push(format!(
                    "  CONSTRAINT {} {condef}",
                    quote_ident(&conname, false)
                ));
            }
        }

        // Non-constraint secondary indexes
        let index_rows = self
            .client
            .query(
                r#"
                SELECT i.indexdef
                FROM pg_catalog.pg_indexes i
                JOIN pg_catalog.pg_class ic ON ic.relname = i.indexname
                JOIN pg_catalog.pg_namespace n ON n.oid = ic.relnamespace AND n.nspname = i.schemaname
                LEFT JOIN pg_catalog.pg_constraint con ON con.conindid = ic.oid
                WHERE i.schemaname = $1 AND i.tablename = $2 AND con.oid IS NULL
                ORDER BY i.indexname
                "#,
                &[&schema, &table],
            )
            .await
            .map_err(|e| format_pg_error("Failed to inspect indexes for DDL", e))?;

        let indexes: Vec<String> = index_rows.into_iter().map(|r| r.get(0)).collect();

        let create_table = format!(
            "CREATE TABLE IF NOT EXISTS {qualified} (\n{}\n);",
            items.join(",\n")
        );

        Ok(PgTableDdl {
            create_table,
            foreign_keys,
            indexes,
            sequence_resets,
        })
    }
}

struct PgTableDdl {
    create_table: String,
    foreign_keys: Vec<String>,
    indexes: Vec<String>,
    sequence_resets: Vec<String>,
}

fn pg_type_is_natively_decoded(ty: &Type) -> bool {
    matches!(
        *ty,
        Type::BOOL
            | Type::INT2
            | Type::INT4
            | Type::INT8
            | Type::FLOAT4
            | Type::FLOAT8
            | Type::JSON
            | Type::JSONB
            | Type::UUID
            | Type::TIMESTAMPTZ
            | Type::TIMESTAMP
            | Type::DATE
            | Type::TIME
            | Type::BYTEA
            | Type::TEXT
            | Type::VARCHAR
            | Type::BPCHAR
            | Type::NAME
            | Type::CHAR
    )
}

fn pg_row_to_object(cols: &[String], row: &Row) -> Value {
    let vals = pg_row_to_values(row);
    let mut map = Map::with_capacity(cols.len());
    for (idx, col) in cols.iter().enumerate() {
        let val = vals.get(idx).cloned().unwrap_or(Value::Null);
        map.insert(col.clone(), val);
    }
    Value::Object(map)
}

fn split_schema_table(target: &str) -> (String, String) {
    if let Some((schema, table)) = target.split_once('.') {
        (schema.to_string(), table.to_string())
    } else {
        ("public".to_string(), target.to_string())
    }
}

fn pg_row_to_values(row: &Row) -> Vec<Value> {
    let mut out = Vec::with_capacity(row.len());
    for (idx, col) in row.columns().iter().enumerate() {
        let val = match *col.type_() {
            Type::BOOL => row
                .try_get::<_, Option<bool>>(idx)
                .ok()
                .flatten()
                .map(Value::Bool)
                .unwrap_or(Value::Null),
            Type::INT2 => row
                .try_get::<_, Option<i16>>(idx)
                .ok()
                .flatten()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            Type::INT4 => row
                .try_get::<_, Option<i32>>(idx)
                .ok()
                .flatten()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            Type::INT8 => row
                .try_get::<_, Option<i64>>(idx)
                .ok()
                .flatten()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            Type::FLOAT4 => row
                .try_get::<_, Option<f32>>(idx)
                .ok()
                .flatten()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            Type::FLOAT8 => row
                .try_get::<_, Option<f64>>(idx)
                .ok()
                .flatten()
                .map(|v| json!(v))
                .unwrap_or(Value::Null),
            Type::JSON | Type::JSONB => row
                .try_get::<_, Option<Value>>(idx)
                .ok()
                .flatten()
                .unwrap_or(Value::Null),
            Type::UUID => row
                .try_get::<_, Option<Uuid>>(idx)
                .ok()
                .flatten()
                .map(|u| Value::String(u.to_string()))
                .unwrap_or(Value::Null),
            Type::TIMESTAMPTZ => row
                .try_get::<_, Option<DateTime<Utc>>>(idx)
                .ok()
                .flatten()
                .map(|dt| Value::String(dt.to_rfc3339()))
                .unwrap_or(Value::Null),
            Type::TIMESTAMP => row
                .try_get::<_, Option<NaiveDateTime>>(idx)
                .ok()
                .flatten()
                .map(|dt| Value::String(dt.to_string()))
                .unwrap_or(Value::Null),
            Type::DATE => row
                .try_get::<_, Option<NaiveDate>>(idx)
                .ok()
                .flatten()
                .map(|d| Value::String(d.to_string()))
                .unwrap_or(Value::Null),
            Type::TIME => row
                .try_get::<_, Option<NaiveTime>>(idx)
                .ok()
                .flatten()
                .map(|t| Value::String(t.to_string()))
                .unwrap_or(Value::Null),
            Type::BYTEA => row
                .try_get::<_, Option<Vec<u8>>>(idx)
                .ok()
                .flatten()
                .map(|b| Value::String(format!("\\x{}", hex_encode(&b))))
                .unwrap_or(Value::Null),
            _ => row
                .try_get::<_, Option<String>>(idx)
                .ok()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null),
        };
        out.push(val);
    }
    out
}

fn build_sql_where_clause(match_values: &Map<String, Value>, is_mysql: bool) -> String {
    match_values
        .iter()
        .map(|(k, v)| {
            let ident = quote_ident(k, is_mysql);
            if v.is_null() {
                format!("{ident} IS NULL")
            } else {
                format!("{ident} = {}", sql_literal(v, is_mysql))
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn format_pg_error(prefix: &str, err: tokio_postgres::Error) -> String {
    if let Some(db_err) = err.as_db_error() {
        let mut lines = vec![format!(
            "{prefix} [{} {}]: {}",
            db_err.severity(),
            db_err.code().code(),
            db_err.message()
        )];
        if let Some(detail) = db_err.detail() {
            lines.push(format!("Detail: {detail}"));
        }
        if let Some(hint) = db_err.hint() {
            lines.push(format!("Hint: {hint}"));
        }
        if let Some(pos) = db_err.position() {
            lines.push(format!("Position: {pos:?}"));
        }
        if let Some(where_) = db_err.where_() {
            lines.push(format!("Where: {where_}"));
        }
        if let Some(schema) = db_err.schema() {
            lines.push(format!("Schema: {schema}"));
        }
        if let Some(table) = db_err.table() {
            lines.push(format!("Table: {table}"));
        }
        if let Some(column) = db_err.column() {
            lines.push(format!("Column: {column}"));
        }
        if let Some(constraint) = db_err.constraint() {
            lines.push(format!("Constraint: {constraint}"));
        }
        lines.join("\n")
    } else {
        format!("{prefix}: {err}\nDetails: {err:?}")
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
