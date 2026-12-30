pub mod export_io;
pub mod mongodb;
pub mod mysql;
pub mod postgres;
pub mod redis;
pub mod utils;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::db::export_io::ExportContext;
use crate::db::mongodb::MongoConnection;
use crate::db::mysql::MysqlConnection;
use crate::db::postgres::PostgresConnection;
use crate::db::redis::RedisConnection;
use crate::models::{
    ConnectionProfile, ConnectionStatus, CreateDatabaseRequest, CreateTableRequest, DbEngine,
    DeleteRowRequest, DropDatabaseRequest, DropTableRequest, ExportProgress, ExportRequest,
    ExportResponse, ImportRequest, ImportResponse, InsertRowRequest, QueryResult, SchemaOverview,
    UpdateRowRequest,
};

pub enum ActiveConnection {
    Postgres(PostgresConnection),
    Mysql(MysqlConnection),
    Redis(RedisConnection),
    Mongodb(MongoConnection),
}

impl ActiveConnection {
    pub fn engine(&self) -> DbEngine {
        match self {
            ActiveConnection::Postgres(_) => DbEngine::Postgres,
            ActiveConnection::Mysql(_) => DbEngine::Mysql,
            ActiveConnection::Redis(_) => DbEngine::Redis,
            ActiveConnection::Mongodb(_) => DbEngine::Mongodb,
        }
    }

    pub fn server_version(&self) -> String {
        match self {
            ActiveConnection::Postgres(c) => c.server_version.clone(),
            ActiveConnection::Mysql(c) => c.server_version.clone(),
            ActiveConnection::Redis(c) => c.server_version.clone(),
            ActiveConnection::Mongodb(c) => c.server_version.clone(),
        }
    }

    pub fn active_database(&self) -> Option<String> {
        match self {
            ActiveConnection::Postgres(c) => Some(c.active_database.clone()),
            ActiveConnection::Mysql(c) => c.active_database.clone(),
            ActiveConnection::Redis(c) => Some(format!("db{}", c.active_db)),
            ActiveConnection::Mongodb(c) => Some(c.default_database.clone()),
        }
    }
}

#[derive(Default)]
pub struct DbManager {
    connections: RwLock<HashMap<String, Arc<ActiveConnection>>>,
    active_exports: RwLock<HashMap<String, Arc<AtomicBool>>>,
}

impl DbManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn test_connection(&self, profile: &ConnectionProfile) -> Result<ConnectionStatus, String> {
        let conn = Self::open_connection(profile).await?;
        Ok(ConnectionStatus {
            profile_id: profile.id.clone(),
            engine: conn.engine(),
            connected: true,
            server_version: Some(conn.server_version()),
            active_database: conn.active_database(),
        })
    }

    pub async fn connect(&self, profile: &ConnectionProfile) -> Result<ConnectionStatus, String> {
        let conn = Arc::new(Self::open_connection(profile).await?);
        let status = ConnectionStatus {
            profile_id: profile.id.clone(),
            engine: conn.engine(),
            connected: true,
            server_version: Some(conn.server_version()),
            active_database: conn.active_database(),
        };
        self.connections
            .write()
            .await
            .insert(profile.id.clone(), conn);
        Ok(status)
    }

    pub async fn disconnect(&self, profile_id: &str) -> Result<(), String> {
        self.connections.write().await.remove(profile_id);
        Ok(())
    }

    pub async fn list_active(&self) -> Vec<ConnectionStatus> {
        let map = self.connections.read().await;
        map.iter()
            .map(|(id, conn)| ConnectionStatus {
                profile_id: id.clone(),
                engine: conn.engine(),
                connected: true,
                server_version: Some(conn.server_version()),
                active_database: conn.active_database(),
            })
            .collect()
    }

    pub async fn introspect(&self, profile_id: &str) -> Result<SchemaOverview, String> {
        let conn = self.get_connection(profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.introspect().await,
            ActiveConnection::Mysql(c) => c.introspect().await,
            ActiveConnection::Redis(c) => c.introspect().await,
            ActiveConnection::Mongodb(c) => c.introspect().await,
        }
    }

    pub async fn execute_query(
        &self,
        profile_id: &str,
        query: &str,
        database: Option<&str>,
    ) -> Result<QueryResult, String> {
        let conn = self.get_connection(profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.execute_query(query).await,
            ActiveConnection::Mysql(c) => c.execute_query(query).await,
            ActiveConnection::Redis(c) => c.execute_query(query).await,
            ActiveConnection::Mongodb(c) => c.execute_query(query, database).await,
        }
    }

    pub async fn export_data(
        &self,
        req: &ExportRequest,
        progress_cb: Option<Arc<dyn Fn(ExportProgress) + Send + Sync>>,
    ) -> Result<ExportResponse, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        let export_id = req
            .export_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_exports
            .write()
            .await
            .insert(export_id.clone(), cancel_flag.clone());

        let ctx = ExportContext::new(export_id.clone(), cancel_flag, progress_cb);
        let result = match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.export_data(req, &ctx).await,
            ActiveConnection::Mysql(c) => c.export_data(req, &ctx).await,
            ActiveConnection::Redis(c) => c.export_data(req, &ctx).await,
            ActiveConnection::Mongodb(c) => c.export_data(req, &ctx).await,
        };

        self.active_exports.write().await.remove(&export_id);
        result
    }

    pub async fn cancel_export(&self, export_id: &str) -> bool {
        if let Some(flag) = self.active_exports.read().await.get(export_id) {
            flag.store(true, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub async fn import_data(&self, req: &ImportRequest) -> Result<ImportResponse, String> {
        const MAX_IMPORT_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB safety cap for in-memory parsing

        let content = if let Some(ref raw) = req.content {
            if raw.len() as u64 > MAX_IMPORT_BYTES {
                return Err(format!(
                    "Import content exceeds the {} MiB limit",
                    MAX_IMPORT_BYTES / (1024 * 1024)
                ));
            }
            raw.clone()
        } else if let Some(ref path) = req.input_path {
            let meta = tokio::fs::metadata(path)
                .await
                .map_err(|e| format!("Failed to stat import file '{path}': {e}"))?;
            if meta.len() > MAX_IMPORT_BYTES {
                return Err(format!(
                    "Import file '{path}' ({} MiB) exceeds the {} MiB limit",
                    meta.len() / (1024 * 1024),
                    MAX_IMPORT_BYTES / (1024 * 1024)
                ));
            }
            tokio::fs::read_to_string(path)
                .await
                .map_err(|e| format!("Failed to read import file '{path}': {e}"))?
        } else {
            return Err("Either input_path or content must be provided for import".to_string());
        };

        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.import_data(req, &content).await,
            ActiveConnection::Mysql(c) => c.import_data(req, &content).await,
            ActiveConnection::Redis(c) => c.import_data(req, &content).await,
            ActiveConnection::Mongodb(c) => c.import_data(req, &content).await,
        }
    }

    pub async fn create_database(&self, req: &CreateDatabaseRequest) -> Result<String, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.create_database(req).await,
            ActiveConnection::Mysql(c) => c.create_database(req).await,
            ActiveConnection::Mongodb(c) => c.create_database(req).await,
            ActiveConnection::Redis(_) => Err(
                "Redis uses fixed numbered databases (0–15). Use SELECT <index> instead."
                    .to_string(),
            ),
        }
    }

    pub async fn drop_database(&self, req: &DropDatabaseRequest) -> Result<String, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => {
                let (msg, replacement) = c.drop_database(req).await?;
                if let Some(new_pg) = replacement {
                    self.connections
                        .write()
                        .await
                        .insert(req.profile_id.clone(), Arc::new(ActiveConnection::Postgres(new_pg)));
                }
                Ok(msg)
            }
            ActiveConnection::Mysql(c) => c.drop_database(req).await,
            ActiveConnection::Mongodb(c) => c.drop_database(req).await,
            ActiveConnection::Redis(_) => Err(
                "Redis does not support DROP DATABASE. Use FLUSHDB to clear keys in the active DB."
                    .to_string(),
            ),
        }
    }

    pub async fn create_table(&self, req: &CreateTableRequest) -> Result<String, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.create_table(req).await,
            ActiveConnection::Mysql(c) => c.create_table(req).await,
            ActiveConnection::Mongodb(c) => c.create_table(req).await,
            ActiveConnection::Redis(_) => Err(
                "Redis is a key-value store and does not have tables. Use SET / HSET in the query editor."
                    .to_string(),
            ),
        }
    }

    pub async fn drop_table(&self, req: &DropTableRequest) -> Result<String, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.drop_table(req).await,
            ActiveConnection::Mysql(c) => c.drop_table(req).await,
            ActiveConnection::Mongodb(c) => c.drop_table(req).await,
            ActiveConnection::Redis(_) => Err(
                "Redis does not have tables. Use DEL <key> to remove keys.".to_string(),
            ),
        }
    }

    pub async fn insert_row(&self, req: &InsertRowRequest) -> Result<String, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.insert_row(req).await,
            ActiveConnection::Mysql(c) => c.insert_row(req).await,
            ActiveConnection::Mongodb(c) => c.insert_row(req).await,
            ActiveConnection::Redis(_) => Err(
                "Redis is a key-value store. Use SET / HSET in the query editor to add keys."
                    .to_string(),
            ),
        }
    }

    pub async fn update_row(&self, req: &UpdateRowRequest) -> Result<String, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.update_row(req).await,
            ActiveConnection::Mysql(c) => c.update_row(req).await,
            ActiveConnection::Mongodb(c) => c.update_row(req).await,
            ActiveConnection::Redis(_) => Err(
                "Redis is a key-value store. Use SET / HSET in the query editor to update keys."
                    .to_string(),
            ),
        }
    }

    pub async fn delete_row(&self, req: &DeleteRowRequest) -> Result<String, String> {
        let conn = self.get_connection(&req.profile_id).await?;
        match conn.as_ref() {
            ActiveConnection::Postgres(c) => c.delete_row(req).await,
            ActiveConnection::Mysql(c) => c.delete_row(req).await,
            ActiveConnection::Mongodb(c) => c.delete_row(req).await,
            ActiveConnection::Redis(_) => Err(
                "Redis is a key-value store. Use DEL <key> in the query editor.".to_string(),
            ),
        }
    }

    async fn get_connection(&self, profile_id: &str) -> Result<Arc<ActiveConnection>, String> {
        self.connections
            .read()
            .await
            .get(profile_id)
            .cloned()
            .ok_or_else(|| "Not connected to this database profile. Connect first.".to_string())
    }

    async fn open_connection(profile: &ConnectionProfile) -> Result<ActiveConnection, String> {
        match profile.engine {
            DbEngine::Postgres => Ok(ActiveConnection::Postgres(
                PostgresConnection::connect(profile).await?,
            )),
            DbEngine::Mysql => Ok(ActiveConnection::Mysql(
                MysqlConnection::connect(profile).await?,
            )),
            DbEngine::Redis => Ok(ActiveConnection::Redis(
                RedisConnection::connect(profile).await?,
            )),
            DbEngine::Mongodb => Ok(ActiveConnection::Mongodb(
                MongoConnection::connect(profile).await?,
            )),
        }
    }
}
