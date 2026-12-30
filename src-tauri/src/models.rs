use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DbEngine {
    Mysql,
    Postgres,
    Redis,
    Mongodb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    #[default]
    Disable,
    Require,
    InsecureSkipVerify,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    pub engine: DbEngine,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub database: Option<String>,
    /// Optional raw connection URI (especially useful for MongoDB Atlas SRV or Redis URLs)
    pub connection_uri: Option<String>,
    #[serde(default)]
    pub tls_mode: TlsMode,
    pub color: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionStatus {
    pub profile_id: String,
    pub engine: DbEngine,
    pub connected: bool,
    pub server_version: Option<String>,
    pub active_database: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    Table,
    Documents,
    KeyValue,
    CommandOutput,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryResult {
    pub kind: ResultKind,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub documents: Vec<Value>,
    pub affected_rows: Option<u64>,
    pub execution_time_ms: u64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityNode {
    pub name: String,
    pub entity_type: String, // "table", "view", "collection", "key"
    pub row_count: Option<i64>,
    pub detail: Option<String>, // e.g., Redis key type + TTL
    pub columns: Vec<ColumnInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseNode {
    pub name: String,
    pub entities: Vec<EntityNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaOverview {
    pub engine: DbEngine,
    pub databases: Vec<DatabaseNode>,
    #[serde(default)]
    pub server_databases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnDefinition {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    pub default_value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTableRequest {
    pub profile_id: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table_name: String,
    pub columns: Vec<ColumnDefinition>,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropTableRequest {
    pub profile_id: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table_name: String,
    pub entity_type: Option<String>,
    pub cascade: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDatabaseRequest {
    pub profile_id: String,
    pub database_name: String,
    pub initial_collection: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropDatabaseRequest {
    pub profile_id: String,
    pub database_name: String,
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InsertRowRequest {
    pub profile_id: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table: String,
    pub values: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRowRequest {
    pub profile_id: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table: String,
    /// Columns & original values identifying the row (primary keys if known, or full original row)
    pub match_values: serde_json::Map<String, Value>,
    /// Columns & new values to set
    pub new_values: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRowRequest {
    pub profile_id: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table: String,
    pub match_values: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DataFormat {
    Sql,
    Json,
    Ndjson,
    Csv,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    pub profile_id: String,
    #[serde(default)]
    pub export_id: Option<String>,
    pub database: Option<String>,
    /// Specific tables/collections/key-pattern to export; empty means entire database
    pub targets: Vec<String>,
    pub format: DataFormat,
    /// Optional file path on desktop; if omitted, content is returned inline (ideal for iOS)
    pub output_path: Option<String>,
    #[serde(default = "default_true")]
    pub include_schema: bool,
    #[serde(default = "default_true")]
    pub include_data: bool,
    #[serde(default)]
    pub drop_table: bool,
    #[serde(default = "default_true")]
    pub wrap_in_transaction: bool,
    #[serde(default)]
    pub batch_size: Option<usize>,
    #[serde(default)]
    pub compress: bool,
    #[serde(default)]
    pub where_clause: Option<String>,
    #[serde(default)]
    pub row_limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResponse {
    pub format: DataFormat,
    pub suggested_filename: String,
    pub records_exported: u64,
    pub bytes_written: usize,
    pub output_path: Option<String>,
    pub content: Option<String>,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub compressed: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportProgress {
    pub export_id: String,
    pub phase: String,
    pub current_target: Option<String>,
    pub targets_completed: usize,
    pub targets_total: usize,
    pub records_exported: u64,
    pub bytes_written: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRequest {
    pub profile_id: String,
    pub database: Option<String>,
    /// Target table or collection name (required for CSV, optional for JSON/NDJSON/SQL)
    pub target: Option<String>,
    pub format: DataFormat,
    /// Either a local file path (desktop) or raw text content (iOS / paste)
    pub input_path: Option<String>,
    pub content: Option<String>,
    pub create_if_missing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResponse {
    pub records_imported: u64,
    pub statements_executed: u64,
    pub warnings: Vec<String>,
    pub execution_time_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryHistoryItem {
    pub id: String,
    pub profile_id: String,
    pub profile_name: String,
    pub engine: DbEngine,
    pub database: Option<String>,
    pub query: String,
    pub executed_at: String,
    pub execution_time_ms: u64,
    pub success: bool,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub engine: DbEngine,
    pub profile_id: Option<String>,
    pub query: String,
    pub updated_at: String,
}
