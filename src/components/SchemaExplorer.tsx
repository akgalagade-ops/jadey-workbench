import { useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Database,
  KeyRound,
  Play,
  Plus,
  RefreshCw,
  Table2,
  Trash2,
} from "lucide-react";
import type { DbEngine, EntityNode, SchemaOverview } from "../types";
import type { SchemaActionState } from "./SchemaActionModal";

interface SchemaExplorerProps {
  schema: SchemaOverview | null;
  loading: boolean;
  onRefresh: () => void;
  onQuickQuery: (query: string, database?: string) => void;
  onSchemaAction: (action: SchemaActionState) => void;
}

function buildQuickQuery(
  engine: DbEngine,
  dbName: string,
  entity: EntityNode
): { query: string; database?: string } {
  switch (engine) {
    case "postgres": {
      const schemaPart = dbName.includes(".")
        ? dbName.split(".").slice(1).join(".")
        : "public";
      return {
        query: `SELECT * FROM "${schemaPart}"."${entity.name}" LIMIT 100;`,
      };
    }
    case "mysql":
      return {
        query: `SELECT * FROM \`${dbName}\`.\`${entity.name}\` LIMIT 100;`,
        database: dbName,
      };
    case "mongodb":
      return {
        query: JSON.stringify(
          {
            database: dbName,
            collection: entity.name,
            action: "find",
            filter: {},
            limit: 50,
          },
          null,
          2
        ),
        database: dbName,
      };
    case "redis": {
      const keyType = entity.detail?.split(" ")[0] ?? "string";
      const escaped = `"${entity.name.replace(/"/g, '\\"')}"`;
      if (keyType === "hash") return { query: `HGETALL ${escaped}` };
      if (keyType === "list") return { query: `LRANGE ${escaped} 0 100` };
      if (keyType === "set") return { query: `SMEMBERS ${escaped}` };
      if (keyType === "zset") return { query: `ZRANGE ${escaped} 0 100 WITHSCORES` };
      return { query: `GET ${escaped}` };
    }
  }
}

export function SchemaExplorer({
  schema,
  loading,
  onRefresh,
  onQuickQuery,
  onSchemaAction,
}: SchemaExplorerProps) {
  const [openDbs, setOpenDbs] = useState<Record<string, boolean>>({});
  const [openEntities, setOpenEntities] = useState<Record<string, boolean>>({});
  const [showAllServerDbs, setShowAllServerDbs] = useState(false);

  if (!schema) {
    return (
      <div className="empty-state" style={{ padding: 20 }}>
        <Database size={24} aria-hidden="true" />
        <p>Connect to a database to browse its schema, collections, or keys.</p>
      </div>
    );
  }

  const supportsDdl = schema.engine !== "redis";
  const entityLabel = schema.engine === "mongodb" ? "Collection" : "Table";

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="toolbar-group" style={{ justifyContent: "space-between" }}>
        {supportsDdl ? (
          <div className="toolbar-group" style={{ gap: 6 }}>
            <button
              type="button"
              onClick={() => onSchemaAction({ type: "create_database" })}
              title="Create new database"
            >
              <Plus size={13} aria-hidden="true" /> DB
            </button>
            <button
              type="button"
              onClick={() => onSchemaAction({ type: "create_table" })}
              title={`Create new ${entityLabel.toLowerCase()}`}
            >
              <Plus size={13} aria-hidden="true" /> {entityLabel}
            </button>
          </div>
        ) : (
          <span className="profile-meta">
            {schema.databases.length} keyspace(s)
          </span>
        )}
        <button
          type="button"
          className="ghost icon-btn"
          onClick={onRefresh}
          disabled={loading}
          aria-label="Refresh schema"
          title="Refresh schema"
        >
          <RefreshCw size={14} aria-hidden="true" />
        </button>
      </div>

      {/* Server Databases summary (useful for PostgreSQL & MySQL to manage/drop any DB on the server) */}
      {supportsDdl && schema.serverDatabases.length > 0 && (
        <div className="schema-db">
          <button
            type="button"
            className="schema-db-header"
            onClick={() => setShowAllServerDbs((prev) => !prev)}
          >
            {showAllServerDbs ? (
              <ChevronDown size={14} aria-hidden="true" />
            ) : (
              <ChevronRight size={14} aria-hidden="true" />
            )}
            <span>Server Databases</span>
            <span
              className="profile-meta"
              style={{ marginLeft: "auto", fontSize: 11 }}
            >
              {schema.serverDatabases.length}
            </span>
          </button>
          {showAllServerDbs && (
            <div className="schema-entities">
              {schema.serverDatabases.map((sdb) => (
                <div key={sdb} className="schema-entity-row">
                  <span
                    style={{
                      display: "inline-flex",
                      alignItems: "center",
                      gap: 6,
                      fontSize: 12.5,
                      paddingLeft: 4,
                    }}
                  >
                    <Database size={12} aria-hidden="true" />
                    {sdb}
                  </span>
                  <button
                    type="button"
                    className="ghost icon-btn danger"
                    aria-label={`Drop database ${sdb}`}
                    title={`Drop database ${sdb}`}
                    onClick={() =>
                      onSchemaAction({
                        type: "drop_database",
                        databaseName: sdb,
                      })
                    }
                  >
                    <Trash2 size={13} aria-hidden="true" />
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {schema.databases.map((db) => {
        const isDbOpen = openDbs[db.name] ?? true;
        const pgSchema =
          schema.engine === "postgres" && db.name.includes(".")
            ? db.name.split(".").slice(1).join(".")
            : "public";
        const rawDbName =
          schema.engine === "postgres" && db.name.includes(".")
            ? db.name.split(".")[0]
            : db.name;

        return (
          <div key={db.name} className="schema-db">
            <div
              style={{
                display: "flex",
                alignItems: "center",
                background: "var(--bg-elevated)",
              }}
            >
              <button
                type="button"
                className="schema-db-header"
                style={{ flex: 1, minWidth: 0 }}
                onClick={() =>
                  setOpenDbs((prev) => ({ ...prev, [db.name]: !isDbOpen }))
                }
              >
                {isDbOpen ? (
                  <ChevronDown size={14} aria-hidden="true" />
                ) : (
                  <ChevronRight size={14} aria-hidden="true" />
                )}
                <Database size={14} aria-hidden="true" />
                <span style={{ overflowWrap: "anywhere" }}>{db.name}</span>
                <span
                  className="profile-meta"
                  style={{ marginLeft: "auto", fontSize: 11 }}
                >
                  {db.entities.length}
                </span>
              </button>

              {supportsDdl && (
                <div style={{ display: "flex", paddingRight: 4 }}>
                  <button
                    type="button"
                    className="ghost icon-btn"
                    aria-label={`Create ${entityLabel.toLowerCase()} in ${db.name}`}
                    title={`Create ${entityLabel.toLowerCase()} in ${db.name}`}
                    onClick={() =>
                      onSchemaAction({
                        type: "create_table",
                        database: rawDbName,
                        schema: pgSchema,
                      })
                    }
                  >
                    <Plus size={13} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    className="ghost icon-btn danger"
                    aria-label={`Drop database ${rawDbName}`}
                    title={`Drop database ${rawDbName}`}
                    onClick={() =>
                      onSchemaAction({
                        type: "drop_database",
                        databaseName: rawDbName,
                      })
                    }
                  >
                    <Trash2 size={13} aria-hidden="true" />
                  </button>
                </div>
              )}
            </div>

            {isDbOpen && (
              <div className="schema-entities">
                {db.entities.length === 0 ? (
                  <div
                    className="profile-meta"
                    style={{ padding: "6px 10px" }}
                  >
                    Empty
                  </div>
                ) : (
                  db.entities.map((ent) => {
                    const key = `${db.name}::${ent.name}`;
                    const isEntOpen = openEntities[key] ?? false;
                    return (
                      <div key={key}>
                        <div className="schema-entity-row">
                          <button
                            type="button"
                            className="schema-entity-btn"
                            onClick={() => {
                              if (ent.columns.length > 0) {
                                setOpenEntities((prev) => ({
                                  ...prev,
                                  [key]: !isEntOpen,
                                }));
                              } else {
                                const q = buildQuickQuery(
                                  schema.engine,
                                  db.name,
                                  ent
                                );
                                onQuickQuery(q.query, q.database);
                              }
                            }}
                          >
                            {ent.entityType === "key" ? (
                              <KeyRound size={13} aria-hidden="true" />
                            ) : (
                              <Table2 size={13} aria-hidden="true" />
                            )}
                            <span style={{ overflowWrap: "anywhere" }}>
                              {ent.name}
                            </span>
                          </button>

                          {ent.detail && (
                            <span
                              className="profile-meta"
                              style={{ fontSize: 11 }}
                            >
                              {ent.detail}
                            </span>
                          )}
                          {ent.rowCount !== undefined &&
                            ent.rowCount !== null && (
                              <span
                                className="profile-meta"
                                style={{ fontSize: 11 }}
                              >
                                ~{ent.rowCount}
                              </span>
                            )}

                          <button
                            type="button"
                            className="ghost icon-btn"
                            aria-label={`Query ${ent.name}`}
                            title="Inspect data"
                            onClick={() => {
                              const q = buildQuickQuery(
                                schema.engine,
                                db.name,
                                ent
                              );
                              onQuickQuery(q.query, q.database);
                            }}
                          >
                            <Play size={13} aria-hidden="true" />
                          </button>

                          {supportsDdl && (
                            <button
                              type="button"
                              className="ghost icon-btn danger"
                              aria-label={`Drop ${ent.entityType} ${ent.name}`}
                              title={`Drop ${ent.entityType} ${ent.name}`}
                              onClick={() =>
                                onSchemaAction({
                                  type: "drop_table",
                                  database: rawDbName,
                                  schema: pgSchema,
                                  tableName: ent.name,
                                  entityType: ent.entityType,
                                })
                              }
                            >
                              <Trash2 size={13} aria-hidden="true" />
                            </button>
                          )}
                        </div>

                        {isEntOpen && ent.columns.length > 0 && (
                          <div className="schema-cols">
                            {ent.columns.map((c) => (
                              <div key={c.name}>
                                {c.isPrimaryKey ? "🔑 " : "• "}
                                <strong>{c.name}</strong>: {c.dataType}
                                {!c.nullable ? " NOT NULL" : ""}
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    );
                  })
                )}
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}
