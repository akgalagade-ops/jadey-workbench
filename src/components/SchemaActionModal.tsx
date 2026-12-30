import { useEffect, useId, useMemo, useRef, useState } from "react";
import { AlertTriangle, Database, Plus, Table2, Trash2, X } from "lucide-react";
import { api } from "../api";
import type {
  ColumnDefinition,
  ConnectionProfile,
  DbEngine,
} from "../types";

export type SchemaActionState =
  | { type: "create_database" }
  | { type: "drop_database"; databaseName?: string }
  | { type: "create_table"; database?: string; schema?: string }
  | {
      type: "drop_table";
      database?: string;
      schema?: string;
      tableName: string;
      entityType?: string;
    };

interface SchemaActionModalProps {
  action: SchemaActionState | null;
  profile: ConnectionProfile | null;
  serverDatabases: string[];
  onClose: () => void;
  onSuccess: (message: string) => void;
}

const PG_TYPES = [
  "SERIAL",
  "BIGSERIAL",
  "INTEGER",
  "BIGINT",
  "TEXT",
  "VARCHAR(255)",
  "BOOLEAN",
  "NUMERIC(10,2)",
  "DOUBLE PRECISION",
  "TIMESTAMP",
  "TIMESTAMPTZ",
  "DATE",
  "UUID",
  "JSONB",
];

const MYSQL_TYPES = [
  "INT AUTO_INCREMENT",
  "BIGINT AUTO_INCREMENT",
  "INT",
  "BIGINT",
  "VARCHAR(255)",
  "TEXT",
  "TINYINT(1)",
  "DECIMAL(10,2)",
  "DOUBLE",
  "DATETIME",
  "TIMESTAMP",
  "DATE",
  "JSON",
];

function defaultColumns(engine: DbEngine): ColumnDefinition[] {
  return [
    {
      name: "id",
      dataType: engine === "postgres" ? "SERIAL" : "INT AUTO_INCREMENT",
      nullable: false,
      primaryKey: true,
      defaultValue: "",
    },
    {
      name: "name",
      dataType: "VARCHAR(255)",
      nullable: false,
      primaryKey: false,
      defaultValue: "",
    },
    {
      name: "created_at",
      dataType: "TIMESTAMP",
      nullable: false,
      primaryKey: false,
      defaultValue: "CURRENT_TIMESTAMP",
    },
  ];
}

export function SchemaActionModal({
  action,
  profile,
  serverDatabases,
  onClose,
  onSuccess,
}: SchemaActionModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  const [dbName, setDbName] = useState("");
  const [initialCollection, setInitialCollection] = useState("items");
  const [schemaName, setSchemaName] = useState("public");
  const [tableName, setTableName] = useState("");
  const [columns, setColumns] = useState<ColumnDefinition[]>([]);
  const [ifNotExists, setIfNotExists] = useState(true);
  const [cascadeOrForce, setCascadeOrForce] = useState(false);
  const [confirmText, setConfirmText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const engine = profile?.engine ?? "postgres";
  const isSql = engine === "postgres" || engine === "mysql";
  const entityWord = engine === "mongodb" ? "Collection" : "Table";

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (action && profile) {
      setError(null);
      setBusy(false);
      setConfirmText("");
      setCascadeOrForce(false);
      setIfNotExists(true);

      if (action.type === "create_database") {
        setDbName("");
        setInitialCollection("items");
      } else if (action.type === "drop_database") {
        setDbName(action.databaseName ?? serverDatabases[0] ?? "");
        setCascadeOrForce(profile.engine === "postgres");
      } else if (action.type === "create_table") {
        setDbName(action.database ?? profile.database ?? "");
        setSchemaName(action.schema ?? "public");
        setTableName("");
        setColumns(defaultColumns(profile.engine));
      } else if (action.type === "drop_table") {
        setDbName(action.database ?? profile.database ?? "");
        setSchemaName(action.schema ?? "public");
        setTableName(action.tableName);
      }

      if (!dialog.open) {
        dialog.showModal();
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [action, profile, serverDatabases]);

  const ddlPreview = useMemo(() => {
    if (!action || !profile) return "";
    const q = (s: string) =>
      engine === "mysql" ? `\`${s}\`` : `"${s}"`;

    if (action.type === "create_database") {
      if (!dbName.trim()) return "";
      if (engine === "mongodb") {
        return `db.getSiblingDB(${JSON.stringify(dbName.trim())}).createCollection(${JSON.stringify(initialCollection.trim() || "default")})`;
      }
      return engine === "mysql"
        ? `CREATE DATABASE IF NOT EXISTS ${q(dbName.trim())};`
        : `CREATE DATABASE ${q(dbName.trim())};`;
    }
    if (action.type === "drop_database") {
      if (!dbName.trim()) return "";
      if (engine === "mongodb") {
        return `db.getSiblingDB(${JSON.stringify(dbName.trim())}).dropDatabase()`;
      }
      return engine === "postgres" && cascadeOrForce
        ? `DROP DATABASE IF EXISTS ${q(dbName.trim())} WITH (FORCE);`
        : `DROP DATABASE IF EXISTS ${q(dbName.trim())};`;
    }
    if (action.type === "create_table") {
      const t = tableName.trim() || "new_table";
      if (engine === "mongodb") {
        return `db.createCollection(${JSON.stringify(t)})`;
      }
      const qual =
        engine === "postgres"
          ? `${q(schemaName.trim() || "public")}.${q(t)}`
          : dbName.trim()
            ? `${q(dbName.trim())}.${q(t)}`
            : q(t);
      const defs = columns
        .filter((c) => c.name.trim())
        .map((c) => {
          let line = `  ${q(c.name.trim())} ${c.dataType.trim()}`;
          if (!c.nullable) line += " NOT NULL";
          if (c.defaultValue?.trim()) line += ` DEFAULT ${c.defaultValue.trim()}`;
          return line;
        });
      const pks = columns
        .filter((c) => c.primaryKey && c.name.trim())
        .map((c) => q(c.name.trim()));
      if (pks.length > 0) {
        defs.push(`  PRIMARY KEY (${pks.join(", ")})`);
      }
      return `CREATE TABLE ${ifNotExists ? "IF NOT EXISTS " : ""}${qual} (\n${defs.join(",\n")}\n);`;
    }
    if (action.type === "drop_table") {
      if (engine === "mongodb") {
        return `db.${action.tableName}.drop()`;
      }
      const kind = action.entityType === "view" ? "VIEW" : "TABLE";
      const qual =
        engine === "postgres"
          ? `${q(schemaName.trim() || "public")}.${q(action.tableName)}`
          : dbName.trim()
            ? `${q(dbName.trim())}.${q(action.tableName)}`
            : q(action.tableName);
      return `DROP ${kind} IF EXISTS ${qual}${engine === "postgres" && cascadeOrForce ? " CASCADE" : ""};`;
    }
    return "";
  }, [
    action,
    profile,
    engine,
    dbName,
    initialCollection,
    schemaName,
    tableName,
    columns,
    ifNotExists,
    cascadeOrForce,
  ]);

  const handleAddColumn = () => {
    setColumns((prev) => [
      ...prev,
      {
        name: "",
        dataType: "VARCHAR(255)",
        nullable: true,
        primaryKey: false,
        defaultValue: "",
      },
    ]);
  };

  const handleUpdateColumn = (
    idx: number,
    patch: Partial<ColumnDefinition>
  ) => {
    setColumns((prev) =>
      prev.map((col, i) => (i === idx ? { ...col, ...patch } : col))
    );
  };

  const handleRemoveColumn = (idx: number) => {
    setColumns((prev) => prev.filter((_, i) => i !== idx));
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!action || !profile) return;

    setBusy(true);
    setError(null);
    try {
      let msg = "";
      if (action.type === "create_database") {
        msg = await api.createDatabase({
          profileId: profile.id,
          databaseName: dbName.trim(),
          initialCollection:
            engine === "mongodb" ? initialCollection.trim() || undefined : undefined,
        });
      } else if (action.type === "drop_database") {
        msg = await api.dropDatabase({
          profileId: profile.id,
          databaseName: dbName.trim(),
          force: cascadeOrForce,
        });
      } else if (action.type === "create_table") {
        msg = await api.createTable({
          profileId: profile.id,
          database: dbName.trim() || undefined,
          schema: engine === "postgres" ? schemaName.trim() || "public" : undefined,
          tableName: tableName.trim(),
          columns: isSql ? columns : [],
          ifNotExists,
        });
      } else if (action.type === "drop_table") {
        msg = await api.dropTable({
          profileId: profile.id,
          database: dbName.trim() || undefined,
          schema: engine === "postgres" ? schemaName.trim() || "public" : undefined,
          tableName: action.tableName,
          entityType: action.entityType,
          cascade: cascadeOrForce,
        });
      }
      onSuccess(msg);
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const isDestructive =
    action?.type === "drop_database" || action?.type === "drop_table";
  const dropTargetName =
    action?.type === "drop_database"
      ? dbName.trim()
      : action?.type === "drop_table"
        ? action.tableName
        : "";
  const confirmReady = !isDestructive || confirmText.trim() === dropTargetName;

  const title =
    action?.type === "create_database"
      ? "Create Database"
      : action?.type === "drop_database"
        ? "Drop Database"
        : action?.type === "create_table"
          ? `Create ${entityWord}`
          : action?.type === "drop_table"
            ? `Drop ${action.entityType === "view" ? "View" : entityWord}`
            : "";

  const typeList = engine === "postgres" ? PG_TYPES : MYSQL_TYPES;

  return (
    <dialog
      ref={dialogRef}
      className="app-dialog"
      style={
        action?.type === "create_table" && isSql
          ? { width: "min(760px, calc(100vw - 24px))" }
          : undefined
      }
      aria-labelledby={titleId}
      onClose={onClose}
    >
      <div className="dialog-header">
        <h1 id={titleId} style={{ display: "flex", alignItems: "center", gap: 8 }}>
          {isDestructive ? (
            <AlertTriangle size={17} style={{ color: "var(--danger)" }} aria-hidden="true" />
          ) : action?.type === "create_database" ? (
            <Database size={17} aria-hidden="true" />
          ) : (
            <Table2 size={17} aria-hidden="true" />
          )}
          {title}
        </h1>
        <button
          type="button"
          className="ghost icon-btn"
          aria-label="Close dialog"
          onClick={onClose}
        >
          <X size={18} aria-hidden="true" />
        </button>
      </div>

      {action && profile && (
        <form onSubmit={handleSubmit} style={{ display: "contents" }}>
          <div className="dialog-body">
            {action.type === "create_database" && (
              <div className="form-grid">
                <div className="form-field full">
                  <label htmlFor="ddl-db-name">New Database Name</label>
                  <input
                    id="ddl-db-name"
                    autoFocus
                    required
                    placeholder="app_analytics"
                    value={dbName}
                    onChange={(e) => setDbName(e.target.value)}
                  />
                </div>
                {engine === "mongodb" && (
                  <div className="form-field full">
                    <label htmlFor="ddl-init-col">
                      Initial Collection Name (MongoDB creates databases with a collection)
                    </label>
                    <input
                      id="ddl-init-col"
                      placeholder="items"
                      value={initialCollection}
                      onChange={(e) => setInitialCollection(e.target.value)}
                    />
                  </div>
                )}
              </div>
            )}

            {action.type === "drop_database" && (
              <>
                <div className="banner error" style={{ margin: 0 }}>
                  This permanently deletes the entire database and all of its
                  data. This action cannot be undone.
                </div>
                <div className="form-field">
                  <label htmlFor="ddl-drop-db">Database to Drop</label>
                  <input
                    id="ddl-drop-db"
                    list="server-db-list"
                    required
                    value={dbName}
                    onChange={(e) => setDbName(e.target.value)}
                  />
                  <datalist id="server-db-list">
                    {serverDatabases.map((d) => (
                      <option key={d} value={d} />
                    ))}
                  </datalist>
                </div>
                {engine === "postgres" && (
                  <label className="checkbox-label">
                    <input
                      type="checkbox"
                      checked={cascadeOrForce}
                      onChange={(e) => setCascadeOrForce(e.target.checked)}
                    />
                    Force drop (terminate active connections with WITH (FORCE))
                  </label>
                )}
                <div className="form-field">
                  <label htmlFor="ddl-confirm-db">
                    Type <strong>{dropTargetName || "database name"}</strong> to confirm
                  </label>
                  <input
                    id="ddl-confirm-db"
                    placeholder={dropTargetName}
                    value={confirmText}
                    onChange={(e) => setConfirmText(e.target.value)}
                  />
                </div>
              </>
            )}

            {action.type === "create_table" && (
              <>
                <div className="form-grid">
                  {engine === "postgres" ? (
                    <div className="form-field">
                      <label htmlFor="ddl-schema">Schema</label>
                      <input
                        id="ddl-schema"
                        value={schemaName}
                        onChange={(e) => setSchemaName(e.target.value)}
                      />
                    </div>
                  ) : (
                    <div className="form-field">
                      <label htmlFor="ddl-target-db">Database</label>
                      <input
                        id="ddl-target-db"
                        list="server-db-list-create"
                        value={dbName}
                        onChange={(e) => setDbName(e.target.value)}
                      />
                      <datalist id="server-db-list-create">
                        {serverDatabases.map((d) => (
                          <option key={d} value={d} />
                        ))}
                      </datalist>
                    </div>
                  )}

                  <div className="form-field">
                    <label htmlFor="ddl-table-name">{entityWord} Name</label>
                    <input
                      id="ddl-table-name"
                      autoFocus
                      required
                      placeholder={engine === "mongodb" ? "orders" : "users"}
                      value={tableName}
                      onChange={(e) => setTableName(e.target.value)}
                    />
                  </div>
                </div>

                {isSql && (
                  <>
                    <label className="checkbox-label">
                      <input
                        type="checkbox"
                        checked={ifNotExists}
                        onChange={(e) => setIfNotExists(e.target.checked)}
                      />
                      Use IF NOT EXISTS
                    </label>

                    <div className="profile-header">
                      <strong style={{ fontSize: 13 }}>Columns</strong>
                      <button type="button" onClick={handleAddColumn}>
                        <Plus size={14} aria-hidden="true" /> Add Column
                      </button>
                    </div>

                    <datalist id="sql-col-types">
                      {typeList.map((t) => (
                        <option key={t} value={t} />
                      ))}
                    </datalist>

                    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                      {columns.map((col, idx) => (
                        <div
                          key={idx}
                          style={{
                            display: "grid",
                            gridTemplateColumns: "1.1fr 1.1fr 0.9fr auto auto auto",
                            gap: 6,
                            alignItems: "center",
                          }}
                        >
                          <input
                            aria-label={`Column ${idx + 1} name`}
                            placeholder="column_name"
                            required
                            value={col.name}
                            onChange={(e) =>
                              handleUpdateColumn(idx, { name: e.target.value })
                            }
                          />
                          <input
                            aria-label={`Column ${idx + 1} type`}
                            list="sql-col-types"
                            placeholder="VARCHAR(255)"
                            required
                            value={col.dataType}
                            onChange={(e) =>
                              handleUpdateColumn(idx, { dataType: e.target.value })
                            }
                          />
                          <input
                            aria-label={`Column ${idx + 1} default`}
                            placeholder="Default"
                            value={col.defaultValue ?? ""}
                            onChange={(e) =>
                              handleUpdateColumn(idx, {
                                defaultValue: e.target.value,
                              })
                            }
                          />
                          <label
                            className="checkbox-label"
                            style={{ fontSize: 12, gap: 4 }}
                            title="Primary Key"
                          >
                            <input
                              type="checkbox"
                              checked={col.primaryKey}
                              onChange={(e) =>
                                handleUpdateColumn(idx, {
                                  primaryKey: e.target.checked,
                                  nullable: e.target.checked ? false : col.nullable,
                                })
                              }
                            />
                            PK
                          </label>
                          <label
                            className="checkbox-label"
                            style={{ fontSize: 12, gap: 4 }}
                            title="Allow NULL"
                          >
                            <input
                              type="checkbox"
                              checked={col.nullable}
                              disabled={col.primaryKey}
                              onChange={(e) =>
                                handleUpdateColumn(idx, {
                                  nullable: e.target.checked,
                                })
                              }
                            />
                            NULL
                          </label>
                          <button
                            type="button"
                            className="ghost icon-btn danger"
                            aria-label={`Remove column ${idx + 1}`}
                            disabled={columns.length <= 1}
                            onClick={() => handleRemoveColumn(idx)}
                          >
                            <Trash2 size={14} aria-hidden="true" />
                          </button>
                        </div>
                      ))}
                    </div>
                  </>
                )}
              </>
            )}

            {action.type === "drop_table" && (
              <>
                <div className="banner error" style={{ margin: 0 }}>
                  This permanently drops{" "}
                  <strong>{action.tableName}</strong> and deletes all stored
                  rows/documents. This action cannot be undone.
                </div>
                {engine === "postgres" && (
                  <label className="checkbox-label">
                    <input
                      type="checkbox"
                      checked={cascadeOrForce}
                      onChange={(e) => setCascadeOrForce(e.target.checked)}
                    />
                    CASCADE (also drop dependent views and foreign key constraints)
                  </label>
                )}
                <div className="form-field">
                  <label htmlFor="ddl-confirm-tbl">
                    Type <strong>{action.tableName}</strong> to confirm
                  </label>
                  <input
                    id="ddl-confirm-tbl"
                    placeholder={action.tableName}
                    value={confirmText}
                    onChange={(e) => setConfirmText(e.target.value)}
                  />
                </div>
              </>
            )}

            {ddlPreview && (
              <div className="form-field">
                <label>Statement Preview</label>
                <pre className="doc-card" style={{ padding: 10, fontSize: 12 }}>
                  {ddlPreview}
                </pre>
              </div>
            )}

            {error && (
              <div className="banner error" style={{ margin: 0 }}>
                {error}
              </div>
            )}
          </div>

          <div className="dialog-footer">
            <button
              type="button"
              autoFocus={isDestructive}
              onClick={onClose}
            >
              Cancel
            </button>
            <button
              type="submit"
              className={isDestructive ? "danger" : "primary"}
              disabled={busy || !confirmReady || (isDestructive && !dropTargetName)}
            >
              {busy
                ? "Executing..."
                : isDestructive
                  ? `Confirm ${title}`
                  : title}
            </button>
          </div>
        </form>
      )}
    </dialog>
  );
}
