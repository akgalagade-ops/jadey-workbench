use std::time::Instant;

use chrono::Utc;
use futures_util::StreamExt;
use mysql_async::prelude::*;
use mysql_async::{Opts, OptsBuilder, Pool, Row, SslOpts, Value as MyVal};
use serde_json::{json, Map, Value};

use crate::db::export_io::{
    build_suggested_filename, safe_filename_part, ExportContext, ExportSink, SimpleZipWriter,
};
use crate::db::utils::{
    escape_sql_string, parse_csv, parse_json_records, quote_ident, split_sql_statements,
    sql_literal, value_to_csv_cell,
};
use crate::models::{
    ColumnInfo, ConnectionProfile, CreateDatabaseRequest, CreateTableRequest, DataFormat,
    DatabaseNode, DbEngine, DeleteRowRequest, DropDatabaseRequest, DropTableRequest, EntityNode,
    ExportRequest, ExportResponse, ImportRequest, ImportResponse, InsertRowRequest, QueryResult,
    ResultKind, SchemaOverview, TlsMode, UpdateRowRequest,
};

pub struct MysqlConnection {
    pub pool: Pool,
    pub server_version: String,
    pub active_database: Option<String>,
}

impl MysqlConnection {
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, String> {
        let opts: Opts = if let Some(uri) = profile
            .connection_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Opts::from_url(uri).map_err(|e| format!("Invalid MySQL URI: {e}"))?
        } else {
            let mut builder = OptsBuilder::default()
                .ip_or_hostname(profile.host.clone())
                .tcp_port(profile.port);
            if let Some(ref u) = profile.username {
                if !u.is_empty() {
                    builder = builder.user(Some(u.clone()));
                }
            }
            if let Some(ref p) = profile.password {
                if !p.is_empty() {
                    builder = builder.pass(Some(p.clone()));
                }
            }
            if let Some(ref db) = profile.database {
                if !db.is_empty() {
                    builder = builder.db_name(Some(db.clone()));
                }
            }
            match profile.tls_mode {
                TlsMode::Disable => {}
                TlsMode::Require => {
                    builder = builder.ssl_opts(Some(SslOpts::default()));
                }
                TlsMode::InsecureSkipVerify => {
                    builder = builder.ssl_opts(Some(
                        SslOpts::default()
                            .with_danger_accept_invalid_certs(true)
                            .with_danger_skip_domain_validation(true),
                    ));
                }
            }
            Opts::from(builder)
        };

        let pool = Pool::new(opts);
        let mut conn = pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL connection failed: {e}"))?;

        let meta: Option<(String, Option<String>)> = conn
            .query_first("SELECT VERSION(), DATABASE()")
            .await
            .map_err(|e| format!("MySQL handshake query failed: {e}"))?;
        let (server_version, active_database) =
            meta.unwrap_or_else(|| ("MySQL".to_string(), profile.database.clone()));

        Ok(Self {
            pool,
            server_version,
            active_database,
        })
    }

    pub async fn introspect(&self) -> Result<SchemaOverview, String> {
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL pool error: {e}"))?;

        let dbs: Vec<String> = if let Some(ref active) = self.active_database {
            vec![active.clone()]
        } else {
            let all: Vec<String> = conn
                .query("SHOW DATABASES")
                .await
                .map_err(|e| format!("MySQL SHOW DATABASES failed: {e}"))?;
            all.into_iter()
                .filter(|d| {
                    !matches!(
                        d.as_str(),
                        "information_schema" | "mysql" | "performance_schema" | "sys"
                    )
                })
                .collect()
        };

        let mut databases = Vec::new();
        for db in dbs {
            let tables: Vec<(String, String, Option<i64>)> = conn
                .exec(
                    "SELECT TABLE_NAME, TABLE_TYPE, TABLE_ROWS \
                     FROM information_schema.TABLES \
                     WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME",
                    (&db,),
                )
                .await
                .map_err(|e| format!("MySQL table introspection failed: {e}"))?;

            let cols: Vec<(String, String, String, String, String)> = conn
                .exec(
                    "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY \
                     FROM information_schema.COLUMNS \
                     WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME, ORDINAL_POSITION",
                    (&db,),
                )
                .await
                .map_err(|e| format!("MySQL column introspection failed: {e}"))?;

            let mut col_map: std::collections::HashMap<String, Vec<ColumnInfo>> =
                std::collections::HashMap::new();
            for (tname, cname, ctype, nullable, ckey) in cols {
                col_map.entry(tname).or_default().push(ColumnInfo {
                    name: cname,
                    data_type: ctype,
                    nullable: nullable == "YES",
                    is_primary_key: ckey == "PRI",
                });
            }

            let entities = tables
                .into_iter()
                .map(|(tname, ttype, rows)| {
                    let entity_type = if ttype.contains("VIEW") {
                        "view"
                    } else {
                        "table"
                    };
                    EntityNode {
                        columns: col_map.remove(&tname).unwrap_or_default(),
                        name: tname,
                        entity_type: entity_type.to_string(),
                        row_count: rows,
                        detail: None,
                    }
                })
                .collect();

            databases.push(DatabaseNode { name: db, entities });
        }

        let all_dbs: Vec<String> = conn
            .query("SHOW DATABASES")
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|d: &String| {
                !matches!(
                    d.as_str(),
                    "information_schema" | "mysql" | "performance_schema" | "sys"
                )
            })
            .collect();

        Ok(SchemaOverview {
            engine: DbEngine::Mysql,
            databases,
            server_databases: all_dbs,
        })
    }

    pub async fn create_database(&self, req: &CreateDatabaseRequest) -> Result<String, String> {
        let name = req.database_name.trim();
        if name.is_empty() {
            return Err("Database name cannot be empty".to_string());
        }
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL pool error: {e}"))?;
        let sql = format!("CREATE DATABASE IF NOT EXISTS {}", quote_ident(name, true));
        conn.query_drop(&sql)
            .await
            .map_err(|e| format!("MySQL CREATE DATABASE failed: {e}"))?;
        Ok(format!("Created MySQL database '{name}'"))
    }

    pub async fn drop_database(&self, req: &DropDatabaseRequest) -> Result<String, String> {
        let name = req.database_name.trim();
        if name.is_empty() {
            return Err("Database name cannot be empty".to_string());
        }
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL pool error: {e}"))?;
        let sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(name, true));
        conn.query_drop(&sql)
            .await
            .map_err(|e| format!("MySQL DROP DATABASE failed: {e}"))?;
        Ok(format!("Dropped MySQL database '{name}'"))
    }

    pub async fn create_table(&self, req: &CreateTableRequest) -> Result<String, String> {
        let table = req.table_name.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        if req.columns.is_empty() {
            return Err("At least one column is required to create a table".to_string());
        }
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL pool error: {e}"))?;

        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.active_database.as_deref());

        let qualified = match db_name {
            Some(db) => format!("{}.{}", quote_ident(db, true), quote_ident(table, true)),
            None => quote_ident(table, true),
        };

        let mut defs = Vec::new();
        let mut pk_cols = Vec::new();
        for col in &req.columns {
            let cname = col.name.trim();
            let ctype = col.data_type.trim();
            if cname.is_empty() || ctype.is_empty() {
                return Err("Every column must have a name and data type".to_string());
            }
            let mut def = format!("{} {}", quote_ident(cname, true), ctype);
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
                pk_cols.push(quote_ident(cname, true));
            }
        }
        if !pk_cols.is_empty() {
            defs.push(format!("PRIMARY KEY ({})", pk_cols.join(", ")));
        }

        let if_not = if req.if_not_exists { "IF NOT EXISTS " } else { "" };
        let sql = format!("CREATE TABLE {if_not}{qualified} (\n  {}\n)", defs.join(",\n  "));
        conn.query_drop(&sql)
            .await
            .map_err(|e| format!("MySQL CREATE TABLE failed: {e}"))?;
        Ok(format!("Created table '{table}'"))
    }

    pub async fn drop_table(&self, req: &DropTableRequest) -> Result<String, String> {
        let table = req.table_name.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL pool error: {e}"))?;

        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.active_database.as_deref());

        let qualified = match db_name {
            Some(db) => format!("{}.{}", quote_ident(db, true), quote_ident(table, true)),
            None => quote_ident(table, true),
        };
        let kind = if req.entity_type.as_deref() == Some("view") {
            "VIEW"
        } else {
            "TABLE"
        };
        let sql = format!("DROP {kind} IF EXISTS {qualified}");
        conn.query_drop(&sql)
            .await
            .map_err(|e| format_mysql_error(&format!("MySQL DROP {kind} failed"), e))?;
        Ok(format!("Dropped {kind} '{table}'"))
    }

    pub async fn insert_row(&self, req: &InsertRowRequest) -> Result<String, String> {
        let table = req.table.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format_mysql_error("MySQL pool error", e))?;
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.active_database.as_deref());
        let qualified = match db_name {
            Some(db) => format!("{}.{}", quote_ident(db, true), quote_ident(table, true)),
            None => quote_ident(table, true),
        };

        let sql = if req.values.is_empty() {
            format!("INSERT INTO {qualified} () VALUES ()")
        } else {
            let cols = req
                .values
                .keys()
                .map(|k| quote_ident(k, true))
                .collect::<Vec<_>>()
                .join(", ");
            let vals = req
                .values
                .values()
                .map(|v| sql_literal(v, true))
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {qualified} ({cols}) VALUES ({vals})")
        };

        conn.query_drop(&sql)
            .await
            .map_err(|e| format_mysql_error("MySQL INSERT failed", e))?;
        Ok(format!("Inserted {} row into '{table}'", conn.affected_rows()))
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
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format_mysql_error("MySQL pool error", e))?;
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.active_database.as_deref());
        let qualified = match db_name {
            Some(db) => format!("{}.{}", quote_ident(db, true), quote_ident(table, true)),
            None => quote_ident(table, true),
        };

        let set_clause = req
            .new_values
            .iter()
            .map(|(k, v)| format!("{} = {}", quote_ident(k, true), sql_literal(v, true)))
            .collect::<Vec<_>>()
            .join(", ");
        let where_clause = req
            .match_values
            .iter()
            .map(|(k, v)| {
                let ident = quote_ident(k, true);
                if v.is_null() {
                    format!("{ident} IS NULL")
                } else {
                    format!("{ident} = {}", sql_literal(v, true))
                }
            })
            .collect::<Vec<_>>()
            .join(" AND ");

        let sql = format!("UPDATE {qualified} SET {set_clause} WHERE {where_clause} LIMIT 1");
        conn.query_drop(&sql)
            .await
            .map_err(|e| format_mysql_error("MySQL UPDATE failed", e))?;
        Ok(format!(
            "Updated {} row(s) in '{table}'",
            conn.affected_rows()
        ))
    }

    pub async fn delete_row(&self, req: &DeleteRowRequest) -> Result<String, String> {
        let table = req.table.trim();
        if table.is_empty() {
            return Err("Table name cannot be empty".to_string());
        }
        if req.match_values.is_empty() {
            return Err("Cannot delete row safely without identifying column values".to_string());
        }
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format_mysql_error("MySQL pool error", e))?;
        let db_name = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.active_database.as_deref());
        let qualified = match db_name {
            Some(db) => format!("{}.{}", quote_ident(db, true), quote_ident(table, true)),
            None => quote_ident(table, true),
        };

        let where_clause = req
            .match_values
            .iter()
            .map(|(k, v)| {
                let ident = quote_ident(k, true);
                if v.is_null() {
                    format!("{ident} IS NULL")
                } else {
                    format!("{ident} = {}", sql_literal(v, true))
                }
            })
            .collect::<Vec<_>>()
            .join(" AND ");

        let sql = format!("DELETE FROM {qualified} WHERE {where_clause} LIMIT 1");
        conn.query_drop(&sql)
            .await
            .map_err(|e| format_mysql_error("MySQL DELETE failed", e))?;
        Ok(format!(
            "Deleted {} row(s) from '{table}'",
            conn.affected_rows()
        ))
    }

    pub async fn execute_query(&self, query: &str) -> Result<QueryResult, String> {
        let started = Instant::now();
        let statements = split_sql_statements(query);
        if statements.is_empty() {
            return Err("Query is empty".to_string());
        }

        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL connection error: {e}"))?;

        let last_idx = statements.len() - 1;
        let mut total_affected: u64 = 0;

        for (idx, stmt) in statements.iter().enumerate() {
            if idx < last_idx {
                conn.query_drop(stmt)
                    .await
                    .map_err(|e| {
                        format_mysql_error(&format!("MySQL error in statement {}", idx + 1), e)
                    })?;
                total_affected += conn.affected_rows();
            } else {
                let mut result = conn
                    .query_iter(stmt)
                    .await
                    .map_err(|e| format_mysql_error("MySQL query error", e))?;

                let columns: Vec<String> = result
                    .columns_ref()
                    .iter()
                    .map(|c| c.name_str().to_string())
                    .collect();

                if !columns.is_empty() {
                    let my_rows: Vec<Row> = result
                        .collect()
                        .await
                        .map_err(|e| format_mysql_error("MySQL row fetch error", e))?;
                    let rows: Vec<Vec<Value>> = my_rows.iter().map(mysql_row_to_values).collect();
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
                    let affected = result.affected_rows();
                    result
                        .drop_result()
                        .await
                        .map_err(|e| format!("MySQL result error: {e}"))?;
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
        ctx.check_cancelled()?;

        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format_mysql_error("MySQL pool error", e))?;

        let db_name = req
            .database
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.active_database.clone())
            .ok_or_else(|| "Select a database to export".to_string())?;

        // Use fully-qualified `db`.`table` identifiers instead of `USE` so we never
        // mutate the active database of a pooled connection.
        let targets = if req.targets.is_empty() {
            let rows: Vec<String> = conn
                .exec(
                    "SELECT TABLE_NAME FROM information_schema.TABLES \
                     WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'BASE TABLE' ORDER BY TABLE_NAME",
                    (&db_name,),
                )
                .await
                .map_err(|e| format_mysql_error("Failed to list MySQL tables", e))?;
            rows
        } else {
            req.targets.clone()
        };

        let targets_total = targets.len();
        ctx.emit("preparing", None, 0, targets_total, 0, 0);

        if targets.is_empty() {
            return Err(format!("No tables found to export in database '{db_name}'"));
        }

        let is_zip = req.format == DataFormat::Csv && targets.len() > 1;
        let suggested_filename = build_suggested_filename(
            &db_name,
            &targets,
            req.format,
            is_zip,
            req.compress,
        );
        let mut sink = ExportSink::create(req.output_path.as_deref(), req.compress, is_zip)?;
        let warnings = Vec::new();
        let batch_size = req.batch_size.unwrap_or(500).clamp(1, 5000);
        let qdb = quote_ident(&db_name, true);

        let export_res: Result<u64, String> = async {
            let mut total_records: u64 = 0;

            match req.format {
                DataFormat::Sql => {
                    sink.write_str(&format!(
                        "-- Jadey Workbench MySQL Export\n-- Database: {}\n-- Generated: {}\n\nSET FOREIGN_KEY_CHECKS=0;\n",
                        db_name,
                        Utc::now().to_rfc3339()
                    ))?;
                    if req.wrap_in_transaction {
                        sink.write_str("START TRANSACTION;\n")?;
                    }
                    sink.write_str("\n")?;

                    for (t_idx, table) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(table),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        let qtable = quote_ident(table, true);
                        let qualified = format!("{qdb}.{qtable}");

                        if req.drop_table {
                            sink.write_str(&format!("DROP TABLE IF EXISTS {qtable};\n"))?;
                        }

                        if req.include_schema {
                            let create_row: Option<(String, String)> = conn
                                .query_first(format!("SHOW CREATE TABLE {qualified}"))
                                .await
                                .map_err(|e| {
                                    format_mysql_error(
                                        &format!("SHOW CREATE TABLE failed for {table}"),
                                        e,
                                    )
                                })?;
                            if let Some((_, ddl)) = create_row {
                                sink.write_str(&format!("{ddl};\n\n"))?;
                            }
                        }

                        if req.include_data {
                            let query_sql = build_mysql_select_query(
                                &qualified,
                                req.where_clause.as_deref(),
                                req.row_limit,
                            );
                            let mut result = conn
                                .query_iter(&query_sql)
                                .await
                                .map_err(|e| {
                                    format_mysql_error(&format!("Export query failed for {table}"), e)
                                })?;
                            let cols: Vec<String> = result
                                .columns_ref()
                                .iter()
                                .map(|c| c.name_str().to_string())
                                .collect();
                            let col_list = cols
                                .iter()
                                .map(|c| quote_ident(c, true))
                                .collect::<Vec<_>>()
                                .join(", ");

                            let mut batch: Vec<String> = Vec::with_capacity(batch_size);
                            if let Some(mut stream) = result
                                .stream::<Row>()
                                .await
                                .map_err(|e| {
                                    format_mysql_error(&format!("Row stream error for {table}"), e)
                                })?
                            {
                                while let Some(row_res) = stream.next().await {
                                    let row = row_res.map_err(|e| {
                                        format_mysql_error(
                                            &format!("Row fetch error for {table}"),
                                            e,
                                        )
                                    })?;
                                    let val_list = (0..row.len())
                                        .map(|i| mysql_val_to_sql_literal(row.as_ref(i)))
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                    batch.push(format!("  ({val_list})"));
                                    total_records += 1;

                                    if batch.len() >= batch_size {
                                        ctx.check_cancelled()?;
                                        sink.write_str(&format!(
                                            "INSERT INTO {qtable} ({col_list}) VALUES\n{};\n",
                                            batch.join(",\n")
                                        ))?;
                                        batch.clear();
                                        ctx.emit(
                                            "exporting",
                                            Some(table),
                                            t_idx,
                                            targets_total,
                                            total_records,
                                            sink.bytes_written_approx(),
                                        );
                                    }
                                }
                            }
                            if !batch.is_empty() {
                                sink.write_str(&format!(
                                    "INSERT INTO {qtable} ({col_list}) VALUES\n{};\n",
                                    batch.join(",\n")
                                ))?;
                            }
                            sink.write_str("\n")?;
                        }
                    }

                    if req.wrap_in_transaction {
                        sink.write_str("COMMIT;\n")?;
                    }
                    sink.write_str("SET FOREIGN_KEY_CHECKS=1;\n")?;
                }
                DataFormat::Json => {
                    let single = targets.len() == 1;
                    sink.write_str(if single { "[\n" } else { "{\n" })?;

                    for (t_idx, table) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(table),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        if !single {
                            if t_idx > 0 {
                                sink.write_str(",\n")?;
                            }
                            let key_json = serde_json::to_string(table)
                                .map_err(|e| format!("JSON key error: {e}"))?;
                            sink.write_str(&format!("  {key_json}: [\n"))?;
                        }

                        let qualified = format!("{qdb}.{}", quote_ident(table, true));
                        let query_sql = build_mysql_select_query(
                            &qualified,
                            req.where_clause.as_deref(),
                            req.row_limit,
                        );
                        let mut result = conn.query_iter(&query_sql).await.map_err(|e| {
                            format_mysql_error(&format!("Export query failed for {table}"), e)
                        })?;
                        let cols: Vec<String> = result
                            .columns_ref()
                            .iter()
                            .map(|c| c.name_str().to_string())
                            .collect();

                        let indent = if single { "  " } else { "    " };
                        let mut first_row = true;
                        if let Some(mut stream) = result.stream::<Row>().await.map_err(|e| {
                            format_mysql_error(&format!("Row stream error for {table}"), e)
                        })? {
                            while let Some(row_res) = stream.next().await {
                                let row = row_res.map_err(|e| {
                                    format_mysql_error(&format!("Row fetch error for {table}"), e)
                                })?;
                                if !first_row {
                                    sink.write_str(",\n")?;
                                }
                                first_row = false;
                                let obj = mysql_row_to_object(&cols, &row);
                                let line = serde_json::to_string(&obj)
                                    .map_err(|e| format!("JSON serialize error: {e}"))?;
                                sink.write_str(indent)?;
                                sink.write_str(&line)?;
                                total_records += 1;

                                if total_records.is_multiple_of(500) {
                                    ctx.check_cancelled()?;
                                    ctx.emit(
                                        "exporting",
                                        Some(table),
                                        t_idx,
                                        targets_total,
                                        total_records,
                                        sink.bytes_written_approx(),
                                    );
                                }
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
                    for (t_idx, table) in targets.iter().enumerate() {
                        ctx.check_cancelled()?;
                        ctx.emit(
                            "exporting",
                            Some(table),
                            t_idx,
                            targets_total,
                            total_records,
                            sink.bytes_written_approx(),
                        );

                        let qualified = format!("{qdb}.{}", quote_ident(table, true));
                        let query_sql = build_mysql_select_query(
                            &qualified,
                            req.where_clause.as_deref(),
                            req.row_limit,
                        );
                        let mut result = conn.query_iter(&query_sql).await.map_err(|e| {
                            format_mysql_error(&format!("Export query failed for {table}"), e)
                        })?;
                        let cols: Vec<String> = result
                            .columns_ref()
                            .iter()
                            .map(|c| c.name_str().to_string())
                            .collect();

                        if let Some(mut stream) = result.stream::<Row>().await.map_err(|e| {
                            format_mysql_error(&format!("Row stream error for {table}"), e)
                        })? {
                            while let Some(row_res) = stream.next().await {
                                let row = row_res.map_err(|e| {
                                    format_mysql_error(&format!("Row fetch error for {table}"), e)
                                })?;
                                let obj = mysql_row_to_object(&cols, &row);
                                let line = if multi {
                                    serde_json::to_string(&json!({ "_table": table, "data": obj }))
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
                                        Some(table),
                                        t_idx,
                                        targets_total,
                                        total_records,
                                        sink.bytes_written_approx(),
                                    );
                                }
                            }
                        };
                    }
                }
                DataFormat::Csv => {
                    if !is_zip {
                        let table = &targets[0];
                        ctx.emit("exporting", Some(table), 0, 1, 0, 0);
                        let qualified = format!("{qdb}.{}", quote_ident(table, true));
                        let query_sql = build_mysql_select_query(
                            &qualified,
                            req.where_clause.as_deref(),
                            req.row_limit,
                        );
                        let mut result = conn.query_iter(&query_sql).await.map_err(|e| {
                            format_mysql_error(&format!("Export query failed for {table}"), e)
                        })?;
                        let cols: Vec<String> = result
                            .columns_ref()
                            .iter()
                            .map(|c| c.name_str().to_string())
                            .collect();

                        let mut wtr = csv::Writer::from_writer(&mut sink);
                        wtr.write_record(&cols)
                            .map_err(|e| format!("CSV header error: {e}"))?;
                        if let Some(mut stream) = result.stream::<Row>().await.map_err(|e| {
                            format_mysql_error(&format!("Row stream error for {table}"), e)
                        })? {
                            while let Some(row_res) = stream.next().await {
                                let row = row_res.map_err(|e| {
                                    format_mysql_error(&format!("Row fetch error for {table}"), e)
                                })?;
                                let vals = mysql_row_to_values(&row);
                                let record: Vec<String> =
                                    vals.iter().map(value_to_csv_cell).collect();
                                wtr.write_record(&record)
                                    .map_err(|e| format!("CSV write error: {e}"))?;
                                total_records += 1;

                                if total_records.is_multiple_of(500) {
                                    ctx.check_cancelled()?;
                                    wtr.flush().map_err(|e| format!("CSV flush error: {e}"))?;
                                    ctx.emit(
                                        "exporting",
                                        Some(table),
                                        0,
                                        1,
                                        total_records,
                                        wtr.get_ref().bytes_written_approx(),
                                    );
                                }
                            }
                        }
                        wtr.flush().map_err(|e| format!("CSV flush error: {e}"))?;
                    } else {
                        let mut zip = SimpleZipWriter::new(&mut sink);
                        for (t_idx, table) in targets.iter().enumerate() {
                            ctx.check_cancelled()?;
                            ctx.emit("exporting", Some(table), t_idx, targets_total, total_records, 0);

                            let qualified = format!("{qdb}.{}", quote_ident(table, true));
                            let query_sql = build_mysql_select_query(
                                &qualified,
                                req.where_clause.as_deref(),
                                req.row_limit,
                            );
                            let mut result = conn.query_iter(&query_sql).await.map_err(|e| {
                                format_mysql_error(&format!("Export query failed for {table}"), e)
                            })?;
                            let cols: Vec<String> = result
                                .columns_ref()
                                .iter()
                                .map(|c| c.name_str().to_string())
                                .collect();

                            let mut csv_buf = Vec::new();
                            {
                                let mut wtr = csv::Writer::from_writer(&mut csv_buf);
                                wtr.write_record(&cols)
                                    .map_err(|e| format!("CSV header error: {e}"))?;
                                if let Some(mut stream) =
                                    result.stream::<Row>().await.map_err(|e| {
                                        format_mysql_error(
                                            &format!("Row stream error for {table}"),
                                            e,
                                        )
                                    })?
                                {
                                    while let Some(row_res) = stream.next().await {
                                        let row = row_res.map_err(|e| {
                                            format_mysql_error(
                                                &format!("Row fetch error for {table}"),
                                                e,
                                            )
                                        })?;
                                        let vals = mysql_row_to_values(&row);
                                        let record: Vec<String> =
                                            vals.iter().map(value_to_csv_cell).collect();
                                        wtr.write_record(&record)
                                            .map_err(|e| format!("CSV write error: {e}"))?;
                                        total_records += 1;
                                        if total_records.is_multiple_of(500) {
                                            ctx.check_cancelled()?;
                                        }
                                    }
                                }
                                wtr.flush().map_err(|e| format!("CSV flush error: {e}"))?;
                            }

                            let entry_name = format!("{}.csv", safe_filename_part(table));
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
        let mut conn = self
            .pool
            .get_conn()
            .await
            .map_err(|e| format!("MySQL pool error: {e}"))?;

        if let Some(ref db_name) = req.database.as_ref().or(self.active_database.as_ref()) {
            if !db_name.is_empty() {
                conn.query_drop(format!("USE {}", quote_ident(db_name, true)))
                    .await
                    .map_err(|e| format!("Failed to select database '{db_name}': {e}"))?;
            }
        }

        let mut records_imported: u64 = 0;
        let mut statements_executed: u64 = 0;
        let mut warnings = Vec::new();

        match req.format {
            DataFormat::Sql => {
                for stmt in split_sql_statements(content) {
                    conn.query_drop(&stmt)
                        .await
                        .map_err(|e| format!("MySQL SQL import failed: {e}"))?;
                    statements_executed += 1;
                    records_imported += conn.affected_rows();
                }
            }
            DataFormat::Csv => {
                let target = req
                    .target
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Target table name is required for CSV import".to_string())?;
                let qtable = quote_ident(target, true);
                let (headers, rows) = parse_csv(content)?;

                if req.create_if_missing {
                    let cols_ddl = headers
                        .iter()
                        .map(|h| format!("{} TEXT", quote_ident(h, true)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    conn.query_drop(format!("CREATE TABLE IF NOT EXISTS {qtable} ({cols_ddl})"))
                        .await
                        .map_err(|e| format!("Failed to create table {target}: {e}"))?;
                    statements_executed += 1;
                }

                let col_list = headers
                    .iter()
                    .map(|h| quote_ident(h, true))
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
                                sql_literal(&Value::String(cell.to_string()), true)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    conn.query_drop(format!(
                        "INSERT INTO {qtable} ({col_list}) VALUES ({val_list})"
                    ))
                    .await
                    .map_err(|e| format!("CSV row insert failed: {e}"))?;
                    records_imported += 1;
                    statements_executed += 1;
                }
            }
            DataFormat::Json | DataFormat::Ndjson => {
                let is_ndjson = req.format == DataFormat::Ndjson;
                let records = parse_json_records(content, is_ndjson)?;

                if !is_ndjson && records.len() == 1 {
                    if let Some(obj) = records[0].as_object() {
                        let all_arrays = !obj.is_empty() && obj.values().all(|v| v.is_array());
                        if all_arrays && req.target.as_deref().unwrap_or("").trim().is_empty() {
                            for (tbl_name, arr_val) in obj {
                                if let Some(arr) = arr_val.as_array() {
                                    let (ins, stmts) = self
                                        .insert_json_objects(
                                            &mut conn,
                                            tbl_name,
                                            arr,
                                            req.create_if_missing,
                                        )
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
                    .insert_json_objects(&mut conn, target, &records, req.create_if_missing)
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
        conn: &mut mysql_async::Conn,
        table: &str,
        records: &[Value],
        create_if_missing: bool,
    ) -> Result<(u64, u64), String> {
        if records.is_empty() {
            return Ok((0, 0));
        }
        let qtable = quote_ident(table, true);
        let mut stmts = 0;

        if create_if_missing {
            if let Some(first_obj) = records.iter().find_map(|v| v.as_object()) {
                let cols_ddl = first_obj
                    .keys()
                    .map(|k| format!("{} TEXT", quote_ident(k, true)))
                    .collect::<Vec<_>>()
                    .join(", ");
                conn.query_drop(format!("CREATE TABLE IF NOT EXISTS {qtable} ({cols_ddl})"))
                    .await
                    .map_err(|e| format!("Failed to create table {table}: {e}"))?;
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
                .map(|k| quote_ident(k, true))
                .collect::<Vec<_>>()
                .join(", ");
            let vals = obj
                .values()
                .map(|v| sql_literal(v, true))
                .collect::<Vec<_>>()
                .join(", ");
            conn.query_drop(format!("INSERT INTO {qtable} ({cols}) VALUES ({vals})"))
                .await
                .map_err(|e| format!("JSON insert failed for {table}: {e}"))?;
            inserted += 1;
            stmts += 1;
        }
        Ok((inserted, stmts))
    }
}

fn build_mysql_select_query(
    qualified_table: &str,
    where_clause: Option<&str>,
    row_limit: Option<u64>,
) -> String {
    let mut sql = format!("SELECT * FROM {qualified_table}");
    if let Some(w) = where_clause.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(&format!(" WHERE {w}"));
    }
    if let Some(limit) = row_limit {
        sql.push_str(&format!(" LIMIT {limit}"));
    }
    sql
}

fn format_mysql_date(y: u16, m: u8, d: u8, h: u8, min: u8, s: u8, us: u32) -> String {
    if h == 0 && min == 0 && s == 0 && us == 0 {
        format!("{y:04}-{m:02}-{d:02}")
    } else if us == 0 {
        format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}.{us:06}")
    }
}

fn format_mysql_time(neg: bool, days: u32, h: u8, m: u8, s: u8, us: u32) -> String {
    let sign = if neg { "-" } else { "" };
    let total_hours = days as u64 * 24 + h as u64;
    if us == 0 {
        format!("{sign}{total_hours:02}:{m:02}:{s:02}")
    } else {
        format!("{sign}{total_hours:02}:{m:02}:{s:02}.{us:06}")
    }
}

fn mysql_val_to_sql_literal(val: Option<&MyVal>) -> String {
    match val {
        None | Some(MyVal::NULL) => "NULL".to_string(),
        Some(MyVal::Int(v)) => v.to_string(),
        Some(MyVal::UInt(v)) => v.to_string(),
        Some(MyVal::Float(v)) => {
            if v.is_finite() {
                v.to_string()
            } else {
                "NULL".to_string()
            }
        }
        Some(MyVal::Double(v)) => {
            if v.is_finite() {
                v.to_string()
            } else {
                "NULL".to_string()
            }
        }
        Some(MyVal::Bytes(b)) => match std::str::from_utf8(b) {
            Ok(s) => escape_sql_string(s, true),
            Err(_) => format!("0x{}", hex_encode(b)),
        },
        Some(MyVal::Date(y, m, d, h, min, s, us)) => {
            format!("'{}'", format_mysql_date(*y, *m, *d, *h, *min, *s, *us))
        }
        Some(MyVal::Time(neg, d, h, m, s, us)) => {
            format!("'{}'", format_mysql_time(*neg, *d, *h, *m, *s, *us))
        }
    }
}

fn mysql_row_to_object(cols: &[String], row: &Row) -> Value {
    let vals = mysql_row_to_values(row);
    let mut map = Map::with_capacity(cols.len());
    for (idx, col) in cols.iter().enumerate() {
        let val = vals.get(idx).cloned().unwrap_or(Value::Null);
        map.insert(col.clone(), val);
    }
    Value::Object(map)
}

fn mysql_row_to_values(row: &Row) -> Vec<Value> {
    (0..row.len())
        .map(|i| match row.as_ref(i) {
            None | Some(MyVal::NULL) => Value::Null,
            Some(MyVal::Int(v)) => json!(v),
            Some(MyVal::UInt(v)) => json!(v),
            Some(MyVal::Float(v)) => json!(v),
            Some(MyVal::Double(v)) => json!(v),
            Some(MyVal::Bytes(b)) => match String::from_utf8(b.clone()) {
                Ok(s) => Value::String(s),
                Err(_) => Value::String(format!("0x{}", hex_encode(b))),
            },
            Some(MyVal::Date(y, m, d, h, min, s, us)) => {
                Value::String(format_mysql_date(*y, *m, *d, *h, *min, *s, *us))
            }
            Some(MyVal::Time(neg, d, h, m, s, us)) => {
                Value::String(format_mysql_time(*neg, *d, *h, *m, *s, *us))
            }
        })
        .collect()
}

fn format_mysql_error(prefix: &str, err: mysql_async::Error) -> String {
    match &err {
        mysql_async::Error::Server(se) => {
            format!(
                "{prefix} [ERROR {} ({})]: {}",
                se.code, se.state, se.message
            )
        }
        _ => format!("{prefix}: {err}\nDetails: {err:?}"),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mysql_time_and_date_formatting() {
        assert_eq!(format_mysql_time(false, 1, 12, 30, 5, 0), "36:30:05");
        assert_eq!(format_mysql_time(true, 0, 2, 5, 9, 123456), "-02:05:09.123456");
        assert_eq!(format_mysql_date(2026, 12, 25, 0, 0, 0, 0), "2026-12-25");
        assert_eq!(
            format_mysql_date(2026, 12, 25, 14, 30, 1, 500),
            "2026-12-25 14:30:01.000500"
        );
    }

    #[test]
    fn test_mysql_binary_sql_literal_is_unquoted_hex() {
        let binary = MyVal::Bytes(vec![0xff, 0x00, 0xab]);
        assert_eq!(mysql_val_to_sql_literal(Some(&binary)), "0xff00ab");
        let text = MyVal::Bytes(b"hi\nthere".to_vec());
        assert_eq!(mysql_val_to_sql_literal(Some(&text)), "'hi\\nthere'");
    }
}
