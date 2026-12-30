use std::time::Instant;

use base64::Engine as _;
use redis::aio::MultiplexedConnection;
use redis::{Client, Value as RedisVal};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use crate::db::export_io::{build_suggested_filename, ExportContext, ExportSink};
use crate::db::utils::{
    parse_csv, parse_json_records, percent_encode_userinfo, tokenize_redis_command,
    value_to_csv_cell,
};
use crate::models::{
    ConnectionProfile, DataFormat, DatabaseNode, DbEngine, EntityNode, ExportRequest,
    ExportResponse, ImportRequest, ImportResponse, QueryResult, ResultKind, SchemaOverview,
    TlsMode,
};

pub struct RedisConnection {
    pub conn: Mutex<MultiplexedConnection>,
    pub server_version: String,
    pub active_db: String,
}

impl RedisConnection {
    pub async fn connect(profile: &ConnectionProfile) -> Result<Self, String> {
        let url = if let Some(uri) = profile
            .connection_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            uri.to_string()
        } else {
            let scheme = match profile.tls_mode {
                TlsMode::Disable => "redis",
                TlsMode::Require | TlsMode::InsecureSkipVerify => "rediss",
            };
            let auth = match (
                profile.username.as_deref().filter(|s| !s.is_empty()),
                profile.password.as_deref().filter(|s| !s.is_empty()),
            ) {
                (Some(u), Some(p)) => format!(
                    "{}:{}@",
                    percent_encode_userinfo(u),
                    percent_encode_userinfo(p)
                ),
                (None, Some(p)) => format!(":{}@", percent_encode_userinfo(p)),
                (Some(u), None) => format!("{}@", percent_encode_userinfo(u)),
                (None, None) => String::new(),
            };
            let db_num = profile
                .database
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("0");
            let insecure_suffix = if profile.tls_mode == TlsMode::InsecureSkipVerify {
                "#insecure"
            } else {
                ""
            };
            format!(
                "{scheme}://{auth}{}:{}/{db_num}{insecure_suffix}",
                profile.host, profile.port
            )
        };

        let client = Client::open(url).map_err(|e| format!("Invalid Redis connection URL: {e}"))?;
        let mut conn = client
            .get_multiplexed_async_connection()
            .await
            .map_err(|e| format!("Redis connection failed: {e}"))?;

        let info: String = redis::cmd("INFO")
            .arg("server")
            .query_async(&mut conn)
            .await
            .map_err(|e| format!("Redis handshake failed: {e}"))?;

        let version = info
            .lines()
            .find_map(|line| line.strip_prefix("redis_version:"))
            .map(|s| format!("Redis {}", s.trim()))
            .unwrap_or_else(|| "Redis".to_string());

        let active_db = profile
            .database
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "0".to_string());

        Ok(Self {
            conn: Mutex::new(conn),
            server_version: version,
            active_db,
        })
    }

    pub async fn introspect(&self) -> Result<SchemaOverview, String> {
        let mut conn = self.conn.lock().await;

        let (_, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(0)
            .arg("MATCH")
            .arg("*")
            .arg("COUNT")
            .arg(200)
            .query_async(&mut *conn)
            .await
            .map_err(|e| format!("Redis SCAN failed: {e}"))?;

        let mut entities = Vec::with_capacity(keys.len());
        if !keys.is_empty() {
            // Batch TYPE and TTL into a single pipelined round-trip instead of 2N sequential RTTs.
            let mut pipe = redis::pipe();
            for key in &keys {
                pipe.cmd("TYPE").arg(key);
                pipe.cmd("TTL").arg(key);
            }
            let meta: Vec<RedisVal> = pipe
                .query_async(&mut *conn)
                .await
                .unwrap_or_default();

            for (idx, key) in keys.into_iter().enumerate() {
                let ktype = match meta.get(idx * 2) {
                    Some(RedisVal::SimpleString(s)) => s.clone(),
                    Some(RedisVal::BulkString(b)) => String::from_utf8_lossy(b).into_owned(),
                    _ => "unknown".to_string(),
                };
                let ttl = match meta.get(idx * 2 + 1) {
                    Some(RedisVal::Int(n)) => *n,
                    _ => -1,
                };
                let ttl_str = if ttl < 0 {
                    "no TTL".to_string()
                } else {
                    format!("{ttl}s")
                };
                entities.push(EntityNode {
                    name: key,
                    entity_type: "key".to_string(),
                    row_count: None,
                    detail: Some(format!("{ktype} • {ttl_str}")),
                    columns: Vec::new(),
                });
            }
        }

        entities.sort_by(|a, b| a.name.cmp(&b.name));

        Ok(SchemaOverview {
            engine: DbEngine::Redis,
            databases: vec![DatabaseNode {
                name: format!("db{}", self.active_db),
                entities,
            }],
            server_databases: vec![format!("db{}", self.active_db)],
        })
    }

    pub async fn execute_query(&self, query: &str) -> Result<QueryResult, String> {
        let started = Instant::now();
        let lines: Vec<&str> = query
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("//"))
            .collect();

        if lines.is_empty() {
            return Err("Redis command is empty".to_string());
        }

        let mut conn = self.conn.lock().await;
        let mut last_val = RedisVal::Nil;
        let mut outputs = Vec::new();

        for line in &lines {
            let tokens = tokenize_redis_command(line)?;
            if tokens.is_empty() {
                continue;
            }
            let mut cmd = redis::cmd(&tokens[0]);
            for arg in &tokens[1..] {
                cmd.arg(arg);
            }
            let val: RedisVal = cmd.query_async(&mut *conn).await.map_err(|e| {
                let mut msg = format!("Redis command '{}' failed: {e}", tokens[0]);
                if let Some(code) = e.code() {
                    msg.push_str(&format!("\nCode: {code}"));
                }
                if let Some(detail) = e.detail() {
                    msg.push_str(&format!("\nDetail: {detail}"));
                }
                msg.push_str(&format!("\nCategory: {}", e.category()));
                msg
            })?;
            outputs.push(json!({
                "command": line,
                "result": redis_val_to_json(&val)
            }));
            last_val = val;
        }

        let elapsed = started.elapsed().as_millis() as u64;

        if lines.len() == 1 {
            let json_val = redis_val_to_json(&last_val);
            match json_val {
                Value::Array(arr) => {
                    let rows = arr
                        .into_iter()
                        .enumerate()
                        .map(|(idx, v)| vec![json!(idx), v])
                        .collect::<Vec<_>>();
                    Ok(QueryResult {
                        kind: ResultKind::KeyValue,
                        columns: vec!["index".to_string(), "value".to_string()],
                        rows,
                        documents: Vec::new(),
                        affected_rows: None,
                        execution_time_ms: elapsed,
                        message: Some(format!("Executed '{}'", lines[0])),
                    })
                }
                other => Ok(QueryResult {
                    kind: ResultKind::KeyValue,
                    columns: vec!["command".to_string(), "result".to_string()],
                    rows: vec![vec![Value::String(lines[0].to_string()), other]],
                    documents: Vec::new(),
                    affected_rows: None,
                    execution_time_ms: elapsed,
                    message: Some(format!("Executed '{}'", lines[0])),
                }),
            }
        } else {
            Ok(QueryResult {
                kind: ResultKind::Documents,
                columns: Vec::new(),
                rows: Vec::new(),
                documents: outputs,
                affected_rows: Some(lines.len() as u64),
                execution_time_ms: elapsed,
                message: Some(format!("Executed {} Redis command(s)", lines.len())),
            })
        }
    }

    pub async fn export_data(
        &self,
        req: &ExportRequest,
        ctx: &ExportContext,
    ) -> Result<ExportResponse, String> {
        if req.format == DataFormat::Sql {
            return Err(
                "SQL dump format is not supported for Redis. Use JSON, NDJSON, or CSV.".to_string(),
            );
        }

        ctx.check_cancelled()?;

        let mut conn = self.conn.lock().await;
        let requested_db = req
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix("db").unwrap_or(s).to_string());
        let switched_db = requested_db
            .as_deref()
            .map(|d| d != self.active_db)
            .unwrap_or(false);
        let export_db = requested_db
            .as_deref()
            .unwrap_or(&self.active_db)
            .to_string();

        if switched_db {
            let _: () = redis::cmd("SELECT")
                .arg(&export_db)
                .query_async(&mut *conn)
                .await
                .map_err(|e| format!("Failed to SELECT Redis DB '{export_db}': {e}"))?;
        }

        let patterns: Vec<String> = if req.targets.is_empty() {
            vec!["*".to_string()]
        } else {
            req.targets
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let patterns = if patterns.is_empty() {
            vec!["*".to_string()]
        } else {
            patterns
        };

        let suggested_filename = build_suggested_filename(
            &format!("redis_db{export_db}"),
            &[],
            req.format,
            false,
            req.compress,
        );
        let mut sink = ExportSink::create(req.output_path.as_deref(), req.compress, false)?;
        let warnings = Vec::new();
        let row_limit = req.row_limit;

        let export_res: Result<u64, String> = async {
            ctx.emit("preparing", Some(&patterns.join(", ")), 0, 1, 0, 0);

            let mut all_keys = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for pattern in &patterns {
                let mut cursor: u64 = 0;
                loop {
                    ctx.check_cancelled()?;
                    let (next_cursor, batch): (u64, Vec<String>) = redis::cmd("SCAN")
                        .arg(cursor)
                        .arg("MATCH")
                        .arg(pattern)
                        .arg("COUNT")
                        .arg(500)
                        .query_async(&mut *conn)
                        .await
                        .map_err(|e| format!("Redis export SCAN failed: {e}"))?;
                    for k in batch {
                        if seen.insert(k.clone()) {
                            all_keys.push(k);
                            if let Some(limit) = row_limit {
                                if all_keys.len() as u64 >= limit {
                                    break;
                                }
                            }
                        }
                    }
                    if let Some(limit) = row_limit {
                        if all_keys.len() as u64 >= limit {
                            break;
                        }
                    }
                    cursor = next_cursor;
                    if cursor == 0 {
                        break;
                    }
                }
            }
            all_keys.sort();

            let total_keys = all_keys.len();
            let mut exported: u64 = 0;

            if req.format == DataFormat::Json {
                sink.write_str("[\n")?;
            } else if req.format == DataFormat::Csv {
                sink.write_str("key,type,pttl,value\n")?;
            }

            // Pipeline in chunks of 500 keys (2 round-trips per 500 keys instead of 1,500)
            for chunk in all_keys.chunks(500) {
                ctx.check_cancelled()?;

                // Pass 1: TYPE + PTTL for all keys in chunk
                let mut meta_pipe = redis::pipe();
                for key in chunk {
                    meta_pipe.cmd("TYPE").arg(key);
                    meta_pipe.cmd("PTTL").arg(key);
                }
                let meta_vals: Vec<RedisVal> = meta_pipe
                    .query_async(&mut *conn)
                    .await
                    .map_err(|e| format!("Redis export TYPE/PTTL pipeline failed: {e}"))?;

                let mut key_meta: Vec<(&String, String, i64)> = Vec::with_capacity(chunk.len());
                for (i, key) in chunk.iter().enumerate() {
                    let ktype = meta_vals
                        .get(i * 2)
                        .and_then(redis_val_to_string)
                        .unwrap_or_else(|| "string".to_string());
                    let pttl = meta_vals
                        .get(i * 2 + 1)
                        .and_then(redis_val_to_i64)
                        .unwrap_or(-1);
                    key_meta.push((key, ktype, pttl));
                }

                // Pass 2: Fetch values in one pipeline
                let mut val_pipe = redis::pipe();
                let mut fetch_indices = Vec::new();
                for (idx, (key, ktype, _)) in key_meta.iter().enumerate() {
                    match ktype.as_str() {
                        "string" => {
                            val_pipe.cmd("GET").arg(*key);
                            fetch_indices.push(idx);
                        }
                        "hash" => {
                            val_pipe.cmd("HGETALL").arg(*key);
                            fetch_indices.push(idx);
                        }
                        "list" => {
                            val_pipe.cmd("LRANGE").arg(*key).arg(0).arg(-1);
                            fetch_indices.push(idx);
                        }
                        "set" => {
                            val_pipe.cmd("SMEMBERS").arg(*key);
                            fetch_indices.push(idx);
                        }
                        "zset" => {
                            val_pipe.cmd("ZRANGE").arg(*key).arg(0).arg(-1).arg("WITHSCORES");
                            fetch_indices.push(idx);
                        }
                        "stream" => {
                            val_pipe.cmd("XRANGE").arg(*key).arg("-").arg("+");
                            fetch_indices.push(idx);
                        }
                        _ => {}
                    }
                }

                let fetched: Vec<RedisVal> = if fetch_indices.is_empty() {
                    Vec::new()
                } else {
                    val_pipe
                        .query_async(&mut *conn)
                        .await
                        .map_err(|e| format!("Redis export value pipeline failed: {e}"))?
                };

                let mut val_iter = fetched.into_iter();
                let mut fetch_pos = 0usize;
                let mut chunk_csv = if req.format == DataFormat::Csv {
                    Some(csv::Writer::from_writer(Vec::new()))
                } else {
                    None
                };

                for (idx, (key, ktype, pttl)) in key_meta.into_iter().enumerate() {
                    let raw_val = if fetch_indices.get(fetch_pos) == Some(&idx) {
                        fetch_pos += 1;
                        val_iter.next()
                    } else {
                        None
                    };
                    let value = match (ktype.as_str(), raw_val) {
                        ("string", Some(v)) => redis_val_to_json_bytes_safe(&v),
                        ("hash", Some(v)) => redis_hash_to_json(&v),
                        ("list", Some(v)) | ("set", Some(v)) => redis_array_to_json(&v),
                        ("zset", Some(v)) => redis_zset_to_json(&v),
                        ("stream", Some(v)) => redis_val_to_json(&v),
                        _ => Value::Null,
                    };

                    let record = json!({
                        "key": key,
                        "type": ktype,
                        "pttl": pttl,
                        "value": value
                    });

                    match req.format {
                        DataFormat::Json => {
                            if exported > 0 {
                                sink.write_str(",\n")?;
                            }
                            let line = serde_json::to_string(&record)
                                .map_err(|e| format!("JSON serialize error: {e}"))?;
                            sink.write_str("  ")?;
                            sink.write_str(&line)?;
                        }
                        DataFormat::Ndjson => {
                            let line = serde_json::to_string(&record)
                                .map_err(|e| format!("NDJSON serialize error: {e}"))?;
                            sink.write_str(&line)?;
                            sink.write_str("\n")?;
                        }
                        DataFormat::Csv => {
                            if let Some(ref mut w) = chunk_csv {
                                w.write_record([
                                    value_to_csv_cell(record.get("key").unwrap_or(&Value::Null)),
                                    value_to_csv_cell(record.get("type").unwrap_or(&Value::Null)),
                                    value_to_csv_cell(record.get("pttl").unwrap_or(&Value::Null)),
                                    value_to_csv_cell(record.get("value").unwrap_or(&Value::Null)),
                                ])
                                .map_err(|e| format!("CSV write error: {e}"))?;
                            }
                        }
                        DataFormat::Sql => unreachable!(),
                    }
                    exported += 1;
                }

                if let Some(mut w) = chunk_csv {
                    w.flush().map_err(|e| format!("CSV flush error: {e}"))?;
                    let buf = w.into_inner().map_err(|e| format!("CSV flush error: {e}"))?;
                    if !buf.is_empty() {
                        std::io::Write::write_all(&mut sink, &buf)
                            .map_err(|e| format!("Failed to write CSV export: {e}"))?;
                    }
                }

                ctx.emit(
                    "exporting",
                    Some(&format!("db{export_db} ({exported}/{total_keys} keys)")),
                    if exported as usize >= total_keys { 1 } else { 0 },
                    1,
                    exported,
                    sink.bytes_written_approx(),
                );
            }

            if req.format == DataFormat::Json {
                sink.write_str("\n]\n")?;
            }

            Ok(exported)
        }
        .await;

        if switched_db {
            let _: Result<(), _> = redis::cmd("SELECT")
                .arg(&self.active_db)
                .query_async(&mut *conn)
                .await;
        }
        drop(conn);

        match export_res {
            Ok(count) => {
                ctx.emit(
                    "finalizing",
                    None,
                    1,
                    1,
                    count,
                    sink.bytes_written_approx(),
                );
                let res = sink.finish(req.format, suggested_filename, count, warnings)?;
                ctx.emit("done", None, 1, 1, res.records_exported, res.bytes_written);
                Ok(res)
            }
            Err(e) => {
                sink.abort();
                if ctx.is_cancelled() {
                    ctx.emit("cancelled", None, 0, 1, 0, 0);
                }
                Err(e)
            }
        }
    }

    pub async fn import_data(&self, req: &ImportRequest, content: &str) -> Result<ImportResponse, String> {
        if req.format == DataFormat::Sql {
            return Err(
                "SQL import is not supported for Redis. Use JSON, NDJSON, or CSV.".to_string(),
            );
        }

        let started = Instant::now();
        let mut conn = self.conn.lock().await;
        let mut records_imported: u64 = 0;
        let mut statements_executed: u64 = 0;
        let mut warnings = Vec::new();

        match req.format {
            DataFormat::Json | DataFormat::Ndjson => {
                let records = parse_json_records(content, req.format == DataFormat::Ndjson)?;
                for rec in records {
                    let Some(obj) = rec.as_object() else {
                        warnings.push("Skipped non-object JSON entry".to_string());
                        continue;
                    };
                    let Some(key) = obj.get("key").and_then(Value::as_str) else {
                        warnings.push("Skipped entry missing 'key' field".to_string());
                        continue;
                    };
                    let ktype = obj
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("string");
                    let pttl = obj.get("pttl").and_then(Value::as_i64).unwrap_or(-1);
                    let val = obj.get("value").cloned().unwrap_or(Value::Null);

                    // Clear existing key before restoring structured types
                    let _: () = redis::cmd("DEL")
                        .arg(key)
                        .query_async(&mut *conn)
                        .await
                        .map_err(|e| format!("Redis DEL failed for '{key}': {e}"))?;

                    match ktype {
                        "string" => {
                            let s = match val {
                                Value::String(s) => s,
                                other => other.to_string(),
                            };
                            let _: () = redis::cmd("SET")
                                .arg(key)
                                .arg(s)
                                .query_async(&mut *conn)
                                .await
                                .map_err(|e| format!("Redis SET failed for '{key}': {e}"))?;
                            statements_executed += 1;
                        }
                        "hash" => {
                            if let Some(map) = val.as_object() {
                                if !map.is_empty() {
                                    let mut cmd = redis::cmd("HSET");
                                    cmd.arg(key);
                                    for (fk, fv) in map {
                                        cmd.arg(fk).arg(match fv {
                                            Value::String(s) => s.clone(),
                                            other => other.to_string(),
                                        });
                                    }
                                    let _: () = cmd
                                        .query_async(&mut *conn)
                                        .await
                                        .map_err(|e| format!("Redis HSET failed for '{key}': {e}"))?;
                                    statements_executed += 1;
                                }
                            }
                        }
                        "list" => {
                            if let Some(arr) = val.as_array() {
                                if !arr.is_empty() {
                                    let mut cmd = redis::cmd("RPUSH");
                                    cmd.arg(key);
                                    for item in arr {
                                        cmd.arg(match item {
                                            Value::String(s) => s.clone(),
                                            other => other.to_string(),
                                        });
                                    }
                                    let _: () = cmd
                                        .query_async(&mut *conn)
                                        .await
                                        .map_err(|e| format!("Redis RPUSH failed for '{key}': {e}"))?;
                                    statements_executed += 1;
                                }
                            }
                        }
                        "set" => {
                            if let Some(arr) = val.as_array() {
                                if !arr.is_empty() {
                                    let mut cmd = redis::cmd("SADD");
                                    cmd.arg(key);
                                    for item in arr {
                                        cmd.arg(match item {
                                            Value::String(s) => s.clone(),
                                            other => other.to_string(),
                                        });
                                    }
                                    let _: () = cmd
                                        .query_async(&mut *conn)
                                        .await
                                        .map_err(|e| format!("Redis SADD failed for '{key}': {e}"))?;
                                    statements_executed += 1;
                                }
                            }
                        }
                        "zset" => {
                            if let Some(arr) = val.as_array() {
                                if !arr.is_empty() {
                                    let mut cmd = redis::cmd("ZADD");
                                    cmd.arg(key);
                                    for item in arr {
                                        if let (Some(member), Some(score)) = (
                                            item.get("member").and_then(Value::as_str),
                                            item.get("score").and_then(Value::as_f64),
                                        ) {
                                            cmd.arg(score).arg(member);
                                        }
                                    }
                                    let _: () = cmd
                                        .query_async(&mut *conn)
                                        .await
                                        .map_err(|e| format!("Redis ZADD failed for '{key}': {e}"))?;
                                    statements_executed += 1;
                                }
                            }
                        }
                        other => {
                            warnings.push(format!("Unsupported Redis key type '{other}' for '{key}'"));
                            continue;
                        }
                    }

                    if pttl > 0 {
                        let _: () = redis::cmd("PEXPIRE")
                            .arg(key)
                            .arg(pttl)
                            .query_async(&mut *conn)
                            .await
                            .map_err(|e| format!("Redis PEXPIRE failed for '{key}': {e}"))?;
                    }
                    records_imported += 1;
                }
            }
            DataFormat::Csv => {
                let (headers, rows) = parse_csv(content)?;
                let key_idx = headers.iter().position(|h| h.eq_ignore_ascii_case("key")).unwrap_or(0);
                let val_idx = headers
                    .iter()
                    .position(|h| h.eq_ignore_ascii_case("value"))
                    .unwrap_or(1.min(headers.len().saturating_sub(1)));
                for row in rows {
                    let key = row.get(key_idx).map(String::as_str).unwrap_or("").trim();
                    let val = row.get(val_idx).map(String::as_str).unwrap_or("");
                    if key.is_empty() {
                        continue;
                    }
                    let _: () = redis::cmd("SET")
                        .arg(key)
                        .arg(val)
                        .query_async(&mut *conn)
                        .await
                        .map_err(|e| format!("Redis CSV SET failed for '{key}': {e}"))?;
                    records_imported += 1;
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
}

fn redis_val_to_json(val: &RedisVal) -> Value {
    match val {
        RedisVal::Nil => Value::Null,
        RedisVal::Int(i) => json!(i),
        RedisVal::BulkString(bytes) => match String::from_utf8(bytes.clone()) {
            Ok(s) => Value::String(s),
            Err(_) => Value::String(format!("<binary {} bytes>", bytes.len())),
        },
        RedisVal::SimpleString(s) => Value::String(s.clone()),
        RedisVal::Okay => Value::String("OK".to_string()),
        RedisVal::Double(f) => json!(f),
        RedisVal::Boolean(b) => Value::Bool(*b),
        RedisVal::Array(arr) | RedisVal::Set(arr) => {
            Value::Array(arr.iter().map(redis_val_to_json).collect())
        }
        RedisVal::Map(pairs) => {
            let mut map = Map::new();
            for (k, v) in pairs {
                let ks = match redis_val_to_json(k) {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                map.insert(ks, redis_val_to_json(v));
            }
            Value::Object(map)
        }
        RedisVal::VerbatimString { text, .. } => Value::String(text.clone()),
        RedisVal::BigNumber(n) => Value::String(n.to_string()),
        other => Value::String(format!("{other:?}")),
    }
}

fn redis_val_to_string(val: &RedisVal) -> Option<String> {
    match val {
        RedisVal::SimpleString(s) => Some(s.clone()),
        RedisVal::BulkString(b) => String::from_utf8(b.clone()).ok(),
        RedisVal::VerbatimString { text, .. } => Some(text.clone()),
        _ => None,
    }
}

fn redis_val_to_i64(val: &RedisVal) -> Option<i64> {
    match val {
        RedisVal::Int(i) => Some(*i),
        RedisVal::SimpleString(s) => s.parse().ok(),
        RedisVal::BulkString(b) => std::str::from_utf8(b).ok().and_then(|s| s.parse().ok()),
        _ => None,
    }
}

fn redis_val_to_json_bytes_safe(val: &RedisVal) -> Value {
    match val {
        RedisVal::Nil => Value::Null,
        RedisVal::BulkString(bytes) => match String::from_utf8(bytes.clone()) {
            Ok(s) => Value::String(s),
            Err(_) => json!({ "$binary": base64::engine::general_purpose::STANDARD.encode(bytes) }),
        },
        other => redis_val_to_json(other),
    }
}

fn redis_hash_to_json(val: &RedisVal) -> Value {
    let mut map = Map::new();
    match val {
        RedisVal::Array(items) => {
            for pair in items.chunks(2) {
                if let [k, v] = pair {
                    let ks = match redis_val_to_json_bytes_safe(k) {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    map.insert(ks, redis_val_to_json_bytes_safe(v));
                }
            }
        }
        RedisVal::Map(pairs) => {
            for (k, v) in pairs {
                let ks = match redis_val_to_json_bytes_safe(k) {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                map.insert(ks, redis_val_to_json_bytes_safe(v));
            }
        }
        _ => {}
    }
    Value::Object(map)
}

fn redis_array_to_json(val: &RedisVal) -> Value {
    match val {
        RedisVal::Array(items) | RedisVal::Set(items) => {
            Value::Array(items.iter().map(redis_val_to_json_bytes_safe).collect())
        }
        _ => Value::Array(Vec::new()),
    }
}

fn redis_zset_to_json(val: &RedisVal) -> Value {
    let mut out = Vec::new();
    if let RedisVal::Array(items) = val {
        for pair in items.chunks(2) {
            if let [m, s] = pair {
                let member = redis_val_to_json_bytes_safe(m);
                let score = match s {
                    RedisVal::Double(f) => json!(f),
                    RedisVal::Int(i) => json!(*i as f64),
                    RedisVal::BulkString(b) => std::str::from_utf8(b)
                        .ok()
                        .and_then(|st| st.parse::<f64>().ok())
                        .map(|f| json!(f))
                        .unwrap_or(Value::Null),
                    _ => redis_val_to_json(s),
                };
                out.push(json!({ "member": member, "score": score }));
            }
        }
    }
    Value::Array(out)
}
