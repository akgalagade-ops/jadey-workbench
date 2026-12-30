mod db;
mod models;
mod storage;
mod tls;

use std::sync::Arc;

use chrono::Utc;
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

use crate::db::DbManager;
use crate::models::{
    ConnectionProfile, ConnectionStatus, CreateDatabaseRequest, CreateTableRequest,
    DeleteRowRequest, DropDatabaseRequest, DropTableRequest, ExportRequest, ExportResponse,
    ImportRequest, ImportResponse, InsertRowRequest, QueryHistoryItem, QueryResult, SavedQuery,
    SchemaOverview, UpdateRowRequest,
};
use crate::storage::LocalStorage;

pub struct AppState {
    pub db: Arc<DbManager>,
    pub storage: Arc<LocalStorage>,
}

#[tauri::command]
async fn list_profiles(state: State<'_, AppState>) -> Result<Vec<ConnectionProfile>, String> {
    state.storage.list_profiles()
}

#[tauri::command]
async fn save_profile(
    state: State<'_, AppState>,
    mut profile: ConnectionProfile,
) -> Result<Vec<ConnectionProfile>, String> {
    let now = Utc::now().to_rfc3339();
    if profile.id.trim().is_empty() {
        profile.id = Uuid::new_v4().to_string();
        profile.created_at = now.clone();
    }
    profile.updated_at = now;
    state.storage.save_profile(profile)
}

#[tauri::command]
async fn delete_profile(
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<Vec<ConnectionProfile>, String> {
    let _ = state.db.disconnect(&profile_id).await;
    state.storage.delete_profile(&profile_id)
}

#[tauri::command]
async fn test_connection(
    state: State<'_, AppState>,
    profile: ConnectionProfile,
) -> Result<ConnectionStatus, String> {
    state.db.test_connection(&profile).await
}

#[tauri::command]
async fn connect_database(
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<ConnectionStatus, String> {
    let profiles = state.storage.list_profiles()?;
    let profile = profiles
        .into_iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| "Connection profile not found".to_string())?;
    state.db.connect(&profile).await
}

#[tauri::command]
async fn disconnect_database(state: State<'_, AppState>, profile_id: String) -> Result<(), String> {
    state.db.disconnect(&profile_id).await
}

#[tauri::command]
async fn list_active_connections(state: State<'_, AppState>) -> Result<Vec<ConnectionStatus>, String> {
    Ok(state.db.list_active().await)
}

#[tauri::command]
async fn introspect_schema(
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<SchemaOverview, String> {
    state.db.introspect(&profile_id).await
}

#[tauri::command]
async fn execute_query(
    state: State<'_, AppState>,
    profile_id: String,
    query: String,
    database: Option<String>,
) -> Result<QueryResult, String> {
    let profiles = state.storage.list_profiles().unwrap_or_default();
    let profile_meta = profiles.into_iter().find(|p| p.id == profile_id);

    let result = state
        .db
        .execute_query(&profile_id, &query, database.as_deref())
        .await;

    if let Some(meta) = profile_meta {
        let (success, elapsed, err_msg) = match &result {
            Ok(res) => (true, res.execution_time_ms, None),
            Err(e) => (false, 0, Some(e.clone())),
        };
        let _ = state.storage.append_history(QueryHistoryItem {
            id: Uuid::new_v4().to_string(),
            profile_id: meta.id,
            profile_name: meta.name,
            engine: meta.engine,
            database,
            query,
            executed_at: Utc::now().to_rfc3339(),
            execution_time_ms: elapsed,
            success,
            error_message: err_msg,
        });
    }

    result
}

#[tauri::command]
async fn export_database(
    app: AppHandle,
    state: State<'_, AppState>,
    request: ExportRequest,
) -> Result<ExportResponse, String> {
    let cb = Arc::new(move |progress: crate::models::ExportProgress| {
        let _ = app.emit("export-progress", &progress);
    });
    state.db.export_data(&request, Some(cb)).await
}

#[tauri::command]
async fn cancel_export(state: State<'_, AppState>, export_id: String) -> Result<bool, String> {
    Ok(state.db.cancel_export(&export_id).await)
}

#[tauri::command]
async fn import_database(
    state: State<'_, AppState>,
    request: ImportRequest,
) -> Result<ImportResponse, String> {
    state.db.import_data(&request).await
}

#[tauri::command]
async fn create_database(
    state: State<'_, AppState>,
    request: CreateDatabaseRequest,
) -> Result<String, String> {
    state.db.create_database(&request).await
}

#[tauri::command]
async fn drop_database(
    state: State<'_, AppState>,
    request: DropDatabaseRequest,
) -> Result<String, String> {
    state.db.drop_database(&request).await
}

#[tauri::command]
async fn create_table(
    state: State<'_, AppState>,
    request: CreateTableRequest,
) -> Result<String, String> {
    state.db.create_table(&request).await
}

#[tauri::command]
async fn drop_table(
    state: State<'_, AppState>,
    request: DropTableRequest,
) -> Result<String, String> {
    state.db.drop_table(&request).await
}

#[tauri::command]
async fn insert_row(
    state: State<'_, AppState>,
    request: InsertRowRequest,
) -> Result<String, String> {
    state.db.insert_row(&request).await
}

#[tauri::command]
async fn update_row(
    state: State<'_, AppState>,
    request: UpdateRowRequest,
) -> Result<String, String> {
    state.db.update_row(&request).await
}

#[tauri::command]
async fn delete_row(
    state: State<'_, AppState>,
    request: DeleteRowRequest,
) -> Result<String, String> {
    state.db.delete_row(&request).await
}

#[tauri::command]
async fn list_query_history(state: State<'_, AppState>) -> Result<Vec<QueryHistoryItem>, String> {
    state.storage.list_history()
}

#[tauri::command]
async fn clear_query_history(state: State<'_, AppState>) -> Result<(), String> {
    state.storage.clear_history()
}

#[tauri::command]
async fn list_saved_queries(state: State<'_, AppState>) -> Result<Vec<SavedQuery>, String> {
    state.storage.list_saved_queries()
}

#[tauri::command]
async fn save_query(
    state: State<'_, AppState>,
    mut query: SavedQuery,
) -> Result<Vec<SavedQuery>, String> {
    if query.id.trim().is_empty() {
        query.id = Uuid::new_v4().to_string();
    }
    query.updated_at = Utc::now().to_rfc3339();
    state.storage.save_query(query)
}

#[tauri::command]
async fn delete_saved_query(
    state: State<'_, AppState>,
    query_id: String,
) -> Result<Vec<SavedQuery>, String> {
    state.storage.delete_saved_query(&query_id)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .map_err(|e| format!("Failed to resolve app_data_dir: {e}"))?;
            let storage = Arc::new(LocalStorage::new(data_dir)?);
            let db = Arc::new(DbManager::new());
            app.manage(AppState { db, storage });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_profiles,
            save_profile,
            delete_profile,
            test_connection,
            connect_database,
            disconnect_database,
            list_active_connections,
            introspect_schema,
            execute_query,
            export_database,
            cancel_export,
            import_database,
            create_database,
            drop_database,
            create_table,
            drop_table,
            insert_row,
            update_row,
            delete_row,
            list_query_history,
            clear_query_history,
            list_saved_queries,
            save_query,
            delete_saved_query
        ])
        .run(tauri::generate_context!())
        .expect("error while running Jadey Workbench");
}
