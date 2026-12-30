export type DbEngine = "mysql" | "postgres" | "redis" | "mongodb";

export type TlsMode = "disable" | "require" | "insecure_skip_verify";

export type DataFormat = "sql" | "json" | "ndjson" | "csv";

export type ResultKind = "table" | "documents" | "key_value" | "command_output";

export interface ConnectionProfile {
  id: string;
  name: string;
  engine: DbEngine;
  host: string;
  port: number;
  username?: string;
  password?: string;
  database?: string;
  connectionUri?: string;
  tlsMode: TlsMode;
  color?: string;
  createdAt: string;
  updatedAt: string;
}

export interface ConnectionStatus {
  profileId: string;
  engine: DbEngine;
  connected: boolean;
  serverVersion?: string;
  activeDatabase?: string;
}

export interface QueryResult {
  kind: ResultKind;
  columns: string[];
  rows: unknown[][];
  documents: unknown[];
  affectedRows?: number;
  executionTimeMs: number;
  message?: string;
}

export interface ColumnInfo {
  name: string;
  dataType: string;
  nullable: boolean;
  isPrimaryKey: boolean;
}

export interface EntityNode {
  name: string;
  entityType: string;
  rowCount?: number;
  detail?: string;
  columns: ColumnInfo[];
}

export interface DatabaseNode {
  name: string;
  entities: EntityNode[];
}

export interface SchemaOverview {
  engine: DbEngine;
  databases: DatabaseNode[];
  serverDatabases: string[];
}

export interface ColumnDefinition {
  name: string;
  dataType: string;
  nullable: boolean;
  primaryKey: boolean;
  defaultValue?: string;
}

export interface CreateTableRequest {
  profileId: string;
  database?: string;
  schema?: string;
  tableName: string;
  columns: ColumnDefinition[];
  ifNotExists: boolean;
}

export interface DropTableRequest {
  profileId: string;
  database?: string;
  schema?: string;
  tableName: string;
  entityType?: string;
  cascade: boolean;
}

export interface CreateDatabaseRequest {
  profileId: string;
  databaseName: string;
  initialCollection?: string;
}

export interface DropDatabaseRequest {
  profileId: string;
  databaseName: string;
  force: boolean;
}

export interface InsertRowRequest {
  profileId: string;
  database?: string;
  schema?: string;
  table: string;
  values: Record<string, unknown>;
}

export interface UpdateRowRequest {
  profileId: string;
  database?: string;
  schema?: string;
  table: string;
  matchValues: Record<string, unknown>;
  newValues: Record<string, unknown>;
}

export interface DeleteRowRequest {
  profileId: string;
  database?: string;
  schema?: string;
  table: string;
  matchValues: Record<string, unknown>;
}

export interface EditableSource {
  database?: string;
  schema?: string;
  table: string;
  primaryKeys: string[];
}

export interface ExportRequest {
  profileId: string;
  exportId?: string;
  database?: string;
  targets: string[];
  format: DataFormat;
  outputPath?: string;
  includeSchema: boolean;
  includeData?: boolean;
  dropTable?: boolean;
  wrapInTransaction?: boolean;
  batchSize?: number;
  compress?: boolean;
  whereClause?: string;
  rowLimit?: number;
}

export interface ExportResponse {
  format: DataFormat;
  suggestedFilename: string;
  recordsExported: number;
  bytesWritten: number;
  outputPath?: string;
  content?: string;
  contentBase64?: string;
  compressed?: boolean;
  warnings?: string[];
}

export interface ExportProgress {
  exportId: string;
  phase: string;
  currentTarget?: string;
  targetsCompleted: number;
  targetsTotal: number;
  recordsExported: number;
  bytesWritten: number;
}

export interface ImportRequest {
  profileId: string;
  database?: string;
  target?: string;
  format: DataFormat;
  inputPath?: string;
  content?: string;
  createIfMissing: boolean;
}

export interface ImportResponse {
  recordsImported: number;
  statementsExecuted: number;
  warnings: string[];
  executionTimeMs: number;
}

export interface QueryHistoryItem {
  id: string;
  profileId: string;
  profileName: string;
  engine: DbEngine;
  database?: string;
  query: string;
  executedAt: string;
  executionTimeMs: number;
  success: boolean;
  errorMessage?: string;
}

export interface SavedQuery {
  id: string;
  name: string;
  engine: DbEngine;
  profileId?: string;
  query: string;
  updatedAt: string;
}

export const ENGINE_META: Record<
  DbEngine,
  {
    label: string;
    short: string;
    defaultPort: number;
    defaultDb: string;
    color: string;
    sampleQuery: string;
    supportsSql: boolean;
    entityPlural: string;
  }
> = {
  postgres: {
    label: "PostgreSQL",
    short: "PG",
    defaultPort: 5432,
    defaultDb: "postgres",
    color: "#336791",
    sampleQuery:
      "SELECT table_schema, table_name\nFROM information_schema.tables\nWHERE table_schema NOT IN ('pg_catalog', 'information_schema')\nLIMIT 50;",
    supportsSql: true,
    entityPlural: "Tables",
  },
  mysql: {
    label: "MySQL",
    short: "MY",
    defaultPort: 3306,
    defaultDb: "mysql",
    color: "#00758f",
    sampleQuery: "SHOW TABLES;",
    supportsSql: true,
    entityPlural: "Tables",
  },
  redis: {
    label: "Redis",
    short: "RD",
    defaultPort: 6379,
    defaultDb: "0",
    color: "#dc382d",
    sampleQuery: "PING\nINFO keyspace\nSCAN 0 MATCH * COUNT 25",
    supportsSql: false,
    entityPlural: "Keys",
  },
  mongodb: {
    label: "MongoDB",
    short: "MG",
    defaultPort: 27017,
    defaultDb: "test",
    color: "#00ed64",
    sampleQuery: JSON.stringify(
      {
        collection: "users",
        action: "find",
        filter: {},
        limit: 25,
      },
      null,
      2
    ),
    supportsSql: false,
    entityPlural: "Collections",
  },
};
