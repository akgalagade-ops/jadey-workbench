import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import type {
  ConnectionProfile,
  ConnectionStatus,
  CreateDatabaseRequest,
  CreateTableRequest,
  DataFormat,
  DeleteRowRequest,
  DropDatabaseRequest,
  DropTableRequest,
  ExportRequest,
  ExportResponse,
  ImportRequest,
  ImportResponse,
  InsertRowRequest,
  QueryHistoryItem,
  QueryResult,
  SavedQuery,
  SchemaOverview,
  UpdateRowRequest,
} from "./types";

export const api = {
  listProfiles: () => invoke<ConnectionProfile[]>("list_profiles"),
  saveProfile: (profile: ConnectionProfile) =>
    invoke<ConnectionProfile[]>("save_profile", { profile }),
  deleteProfile: (profileId: string) =>
    invoke<ConnectionProfile[]>("delete_profile", { profileId }),

  testConnection: (profile: ConnectionProfile) =>
    invoke<ConnectionStatus>("test_connection", { profile }),
  connectDatabase: (profileId: string) =>
    invoke<ConnectionStatus>("connect_database", { profileId }),
  disconnectDatabase: (profileId: string) =>
    invoke<void>("disconnect_database", { profileId }),
  listActiveConnections: () =>
    invoke<ConnectionStatus[]>("list_active_connections"),

  introspectSchema: (profileId: string) =>
    invoke<SchemaOverview>("introspect_schema", { profileId }),

  executeQuery: (profileId: string, query: string, database?: string) =>
    invoke<QueryResult>("execute_query", { profileId, query, database }),

  exportDatabase: (request: ExportRequest) =>
    invoke<ExportResponse>("export_database", { request }),
  cancelExport: (exportId: string) =>
    invoke<boolean>("cancel_export", { exportId }),
  importDatabase: (request: ImportRequest) =>
    invoke<ImportResponse>("import_database", { request }),

  createDatabase: (request: CreateDatabaseRequest) =>
    invoke<string>("create_database", { request }),
  dropDatabase: (request: DropDatabaseRequest) =>
    invoke<string>("drop_database", { request }),
  createTable: (request: CreateTableRequest) =>
    invoke<string>("create_table", { request }),
  dropTable: (request: DropTableRequest) =>
    invoke<string>("drop_table", { request }),

  insertRow: (request: InsertRowRequest) =>
    invoke<string>("insert_row", { request }),
  updateRow: (request: UpdateRowRequest) =>
    invoke<string>("update_row", { request }),
  deleteRow: (request: DeleteRowRequest) =>
    invoke<string>("delete_row", { request }),

  listQueryHistory: () => invoke<QueryHistoryItem[]>("list_query_history"),
  clearQueryHistory: () => invoke<void>("clear_query_history"),

  listSavedQueries: () => invoke<SavedQuery[]>("list_saved_queries"),
  saveQuery: (query: SavedQuery) =>
    invoke<SavedQuery[]>("save_query", { query }),
  deleteSavedQuery: (queryId: string) =>
    invoke<SavedQuery[]>("delete_saved_query", { queryId }),
};

export function isMobileViewport(): boolean {
  if (typeof window === "undefined") return false;
  return (
    /iPad|iPhone|iPod/.test(navigator.userAgent) ||
    window.matchMedia("(pointer: coarse)").matches
  );
}

export type SavePathResult =
  | { status: "selected"; path: string }
  | { status: "cancelled" }
  | { status: "unavailable" };

export async function pickSavePath(
  suggestedName: string,
  format: DataFormat,
  opts?: { isZip?: boolean; compress?: boolean }
): Promise<SavePathResult> {
  try {
    let filterName: string;
    let extensions: string[];
    if (opts?.isZip) {
      filterName = "ZIP Archive";
      extensions = ["zip"];
    } else if (opts?.compress) {
      filterName = `${format.toUpperCase()} Gzip`;
      extensions = ["gz"];
    } else {
      const extMap: Record<DataFormat, string[]> = {
        sql: ["sql"],
        json: ["json"],
        ndjson: ["ndjson", "jsonl"],
        csv: ["csv"],
      };
      filterName = format.toUpperCase();
      extensions = extMap[format];
    }
    const path = await save({
      defaultPath: suggestedName,
      filters: [{ name: filterName, extensions }],
    });
    if (path === null) {
      return { status: "cancelled" };
    }
    return { status: "selected", path };
  } catch {
    // On iOS or when dialog is unavailable, fall back to browser/WebView download
    return { status: "unavailable" };
  }
}

export async function pickOpenPath(format: DataFormat): Promise<string | null> {
  try {
    const extMap: Record<DataFormat, string[]> = {
      sql: ["sql", "txt"],
      json: ["json"],
      ndjson: ["ndjson", "jsonl", "txt"],
      csv: ["csv", "txt"],
    };
    const selected = await open({
      multiple: false,
      filters: [{ name: format.toUpperCase(), extensions: extMap[format] }],
    });
    if (typeof selected === "string") return selected;
    return null;
  } catch {
    return null;
  }
}

export function triggerTextDownload(filename: string, content: string): void {
  const blob = new Blob([content], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}

export function triggerBase64Download(
  filename: string,
  base64: string,
  mimeType = "application/octet-stream"
): void {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  const blob = new Blob([bytes], { type: mimeType });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}
