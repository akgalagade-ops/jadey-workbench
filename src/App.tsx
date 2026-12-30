import { useCallback, useEffect, useState } from "react";
import {
  Bookmark,
  Database,
  Download,
  Edit3,
  History,
  Play,
  Plug,
  Plus,
  Save,
  Server,
  Sparkles,
  Terminal,
  Trash2,
  Unplug,
  Upload,
} from "lucide-react";
import { api } from "./api";
import { ConnectionModal } from "./components/ConnectionModal";
import { ExportImportModal } from "./components/ExportImportModal";
import { ResultsViewer } from "./components/ResultsViewer";
import { RowEditorModal, type RowEditorState } from "./components/RowEditorModal";
import {
  SchemaActionModal,
  type SchemaActionState,
} from "./components/SchemaActionModal";
import { SchemaExplorer } from "./components/SchemaExplorer";
import {
  ENGINE_META,
  type ConnectionProfile,
  type ConnectionStatus,
  type DbEngine,
  type EditableSource,
  type QueryHistoryItem,
  type QueryResult,
  type SavedQuery,
  type SchemaOverview,
} from "./types";

function stripIdentQuotes(s: string): string {
  return s.trim().replace(/^["`]|["`]$/g, "");
}

function inferEditableSource(
  engine: DbEngine,
  query: string,
  activeDb: string | undefined,
  schema: SchemaOverview | null
): EditableSource | null {
  const trimmed = query.trim();
  if (engine === "redis") return null;

  if (engine === "mongodb") {
    try {
      if (trimmed.startsWith("{")) {
        const parsed = JSON.parse(trimmed) as {
          collection?: string;
          database?: string;
        };
        if (parsed.collection) {
          return {
            database: parsed.database || activeDb,
            table: parsed.collection,
            primaryKeys: ["_id"],
          };
        }
      } else {
        const m = trimmed.match(/^db\.([A-Za-z0-9_$-]+)\.(find|aggregate)\s*\(/i);
        if (m) {
          return {
            database: activeDb,
            table: m[1],
            primaryKeys: ["_id"],
          };
        }
      }
    } catch {
      return null;
    }
    return null;
  }

  // SQL (Postgres / MySQL): match single-table SELECT without JOIN
  if (!/^\s*select\b/i.test(trimmed) || /\bjoin\b/i.test(trimmed)) {
    return null;
  }
  const match = trimmed.match(
    /\bfrom\s+((?:["`]?[A-Za-z0-9_$-]+["`]?\.)?["`]?[A-Za-z0-9_$-]+["`]?)/i
  );
  if (!match) return null;

  const rawTarget = match[1];
  let partA: string | undefined;
  let tableName: string;
  if (rawTarget.includes(".")) {
    const [a, b] = rawTarget.split(".");
    partA = stripIdentQuotes(a);
    tableName = stripIdentQuotes(b);
  } else {
    tableName = stripIdentQuotes(rawTarget);
  }

  let primaryKeys: string[] = [];
  if (schema) {
    for (const db of schema.databases) {
      const dbSchema =
        engine === "postgres" && db.name.includes(".")
          ? db.name.split(".").slice(1).join(".")
          : db.name;
      if (partA && dbSchema !== partA && db.name !== partA) continue;
      const ent = db.entities.find((e) => e.name === tableName);
      if (ent) {
        primaryKeys = ent.columns
          .filter((c) => c.isPrimaryKey)
          .map((c) => c.name);
        break;
      }
    }
  }

  if (engine === "postgres") {
    return {
      schema: partA || "public",
      table: tableName,
      primaryKeys,
    };
  }
  return {
    database: partA || activeDb,
    table: tableName,
    primaryKeys,
  };
}

type SidebarTab = "connections" | "schema" | "history";
type MobileView = "connections" | "schema" | "query" | "history";

export function App() {
  const [profiles, setProfiles] = useState<ConnectionProfile[]>([]);
  const [activeStatuses, setActiveStatuses] = useState<Record<string, ConnectionStatus>>({});
  const [selectedProfileId, setSelectedProfileId] = useState<string | null>(null);
  const [schema, setSchema] = useState<SchemaOverview | null>(null);
  const [schemaLoading, setSchemaLoading] = useState(false);

  const [queryText, setQueryText] = useState("");
  const [targetDb, setTargetDb] = useState("");
  const [queryResult, setQueryResult] = useState<QueryResult | null>(null);
  const [queryError, setQueryError] = useState<string | null>(null);
  const [runningQuery, setRunningQuery] = useState(false);

  const [history, setHistory] = useState<QueryHistoryItem[]>([]);
  const [savedQueries, setSavedQueries] = useState<SavedQuery[]>([]);
  const [connectingId, setConnectingId] = useState<string | null>(null);
  const [globalError, setGlobalError] = useState<string | null>(null);
  const [globalNotice, setGlobalNotice] = useState<string | null>(null);

  const [sidebarTab, setSidebarTab] = useState<SidebarTab>("connections");
  const [mobileView, setMobileView] = useState<MobileView>("connections");

  const [connModalOpen, setConnModalOpen] = useState(false);
  const [editingProfile, setEditingProfile] = useState<ConnectionProfile | null>(null);
  const [ioModalOpen, setIoModalOpen] = useState(false);
  const [ioInitialMode, setIoInitialMode] = useState<"export" | "import">("export");
  const [schemaAction, setSchemaAction] = useState<SchemaActionState | null>(null);
  const [editableSource, setEditableSource] = useState<EditableSource | null>(null);
  const [lastExecutedQuery, setLastExecutedQuery] = useState<{
    query: string;
    database?: string;
  } | null>(null);
  const [rowEditorState, setRowEditorState] = useState<RowEditorState | null>(null);

  const selectedProfile =
    profiles.find((p) => p.id === selectedProfileId) ?? null;
  const activeStatus = selectedProfileId
    ? activeStatuses[selectedProfileId] ?? null
    : null;

  const refreshMetadata = useCallback(async () => {
    try {
      const [profs, activeList, hist, saved] = await Promise.all([
        api.listProfiles(),
        api.listActiveConnections(),
        api.listQueryHistory(),
        api.listSavedQueries(),
      ]);
      setProfiles(profs);
      const statusMap: Record<string, ConnectionStatus> = {};
      for (const s of activeList) {
        statusMap[s.profileId] = s;
      }
      setActiveStatuses(statusMap);
      setHistory(hist);
      setSavedQueries(saved);
    } catch (err) {
      setGlobalError(String(err));
    }
  }, []);

  useEffect(() => {
    refreshMetadata();
  }, [refreshMetadata]);

  const loadSchema = useCallback(async (profileId: string) => {
    setSchemaLoading(true);
    try {
      const overview = await api.introspectSchema(profileId);
      setSchema(overview);
    } catch (err) {
      setGlobalError(String(err));
    } finally {
      setSchemaLoading(false);
    }
  }, []);

  const handleConnect = async (profile: ConnectionProfile) => {
    setConnectingId(profile.id);
    setGlobalError(null);
    try {
      const status = await api.connectDatabase(profile.id);
      setActiveStatuses((prev) => ({ ...prev, [profile.id]: status }));
      setSelectedProfileId(profile.id);
      setTargetDb(status.activeDatabase ?? profile.database ?? "");
      if (!queryText.trim()) {
        setQueryText(ENGINE_META[profile.engine].sampleQuery);
      }
      await loadSchema(profile.id);
      setSidebarTab("schema");
      setMobileView("query");
    } catch (err) {
      setGlobalError(String(err));
    } finally {
      setConnectingId(null);
    }
  };

  const handleDisconnect = async (profileId: string) => {
    try {
      await api.disconnectDatabase(profileId);
      setActiveStatuses((prev) => {
        const next = { ...prev };
        delete next[profileId];
        return next;
      });
      if (selectedProfileId === profileId) {
        setSchema(null);
      }
    } catch (err) {
      setGlobalError(String(err));
    }
  };

  const handleDeleteProfile = async (profileId: string) => {
    try {
      const updated = await api.deleteProfile(profileId);
      setProfiles(updated);
      setActiveStatuses((prev) => {
        const next = { ...prev };
        delete next[profileId];
        return next;
      });
      if (selectedProfileId === profileId) {
        setSelectedProfileId(null);
        setSchema(null);
      }
    } catch (err) {
      setGlobalError(String(err));
    }
  };

  const handleRunQuery = async (overrideQuery?: string, overrideDb?: string) => {
    if (!selectedProfileId || !activeStatus) {
      setQueryError("Connect to a database first before executing a query.");
      return;
    }
    const q = (overrideQuery ?? queryText).trim();
    if (!q) return;

    setRunningQuery(true);
    setQueryError(null);
    try {
      const dbArg = (overrideDb ?? targetDb).trim() || undefined;
      const res = await api.executeQuery(selectedProfileId, q, dbArg);
      setQueryResult(res);
      setLastExecutedQuery({ query: q, database: dbArg });
      if (selectedProfile) {
        setEditableSource(
          inferEditableSource(selectedProfile.engine, q, dbArg, schema)
        );
      }
      const hist = await api.listQueryHistory();
      setHistory(hist);
    } catch (err) {
      setQueryError(String(err));
      const hist = await api.listQueryHistory().catch(() => history);
      setHistory(hist);
    } finally {
      setRunningQuery(false);
    }
  };

  const handleDeleteRow = async (rowObj: Record<string, unknown>) => {
    if (!selectedProfile || !editableSource) return;
    const confirmed = window.confirm(
      `Delete this ${selectedProfile.engine === "mongodb" ? "document" : "row"} from '${editableSource.table}'?`
    );
    if (!confirmed) return;

    const matchValues: Record<string, unknown> = {};
    const pks = editableSource.primaryKeys.filter((k) => k in rowObj);
    if (pks.length > 0) {
      for (const pk of pks) matchValues[pk] = rowObj[pk];
    } else {
      Object.assign(matchValues, rowObj);
    }

    try {
      const msg = await api.deleteRow({
        profileId: selectedProfile.id,
        database: editableSource.database,
        schema: editableSource.schema,
        table: editableSource.table,
        matchValues,
      });
      setGlobalNotice(msg);
      if (lastExecutedQuery) {
        await handleRunQuery(lastExecutedQuery.query, lastExecutedQuery.database);
      }
    } catch (err) {
      setQueryError(String(err));
    }
  };

  const handleSaveCurrentQuery = async () => {
    if (!selectedProfile || !queryText.trim()) return;
    const name = window.prompt(
      "Name for this saved query:",
      `${selectedProfile.name} query`
    );
    if (!name?.trim()) return;
    try {
      const updated = await api.saveQuery({
        id: "",
        name: name.trim(),
        engine: selectedProfile.engine,
        profileId: selectedProfile.id,
        query: queryText,
        updatedAt: "",
      });
      setSavedQueries(updated);
    } catch (err) {
      setGlobalError(String(err));
    }
  };

  const handleQuickQuery = (q: string, db?: string) => {
    setQueryText(q);
    if (db) setTargetDb(db);
    setMobileView("query");
    handleRunQuery(q, db);
  };

  const showSidebarOnMobile = mobileView !== "query";

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <div className="brand-icon" aria-hidden="true">
            <Database size={17} />
          </div>
          <div>
            <div className="brand-title">Jadey Workbench</div>
          </div>
          {selectedProfile && activeStatus && (
            <div className="status-pill" title={activeStatus.serverVersion}>
              <span className="status-dot online" />
              <strong>{selectedProfile.name}</strong>
              <span>({ENGINE_META[selectedProfile.engine].short})</span>
            </div>
          )}
        </div>

        <div className="topbar-actions">
          <button
            type="button"
            disabled={!selectedProfile || !activeStatus}
            onClick={() => {
              setIoInitialMode("export");
              setIoModalOpen(true);
            }}
          >
            <Download size={15} aria-hidden="true" />
            Export
          </button>
          <button
            type="button"
            disabled={!selectedProfile || !activeStatus}
            onClick={() => {
              setIoInitialMode("import");
              setIoModalOpen(true);
            }}
          >
            <Upload size={15} aria-hidden="true" />
            Import
          </button>
          <button
            type="button"
            className="primary"
            onClick={() => {
              setEditingProfile(null);
              setConnModalOpen(true);
            }}
          >
            <Plus size={15} aria-hidden="true" />
            New Connection
          </button>
        </div>
      </header>

      {globalError && (
        <div className="banner error" role="alert" style={{ margin: "8px 12px 0" }}>
          <span>{globalError}</span>
          <button
            type="button"
            className="ghost"
            style={{ float: "right", minBlockSize: "auto", padding: "0 6px" }}
            onClick={() => setGlobalError(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {globalNotice && (
        <div className="banner success" role="status" style={{ margin: "8px 12px 0" }}>
          <span>{globalNotice}</span>
          <button
            type="button"
            className="ghost"
            style={{ float: "right", minBlockSize: "auto", padding: "0 6px" }}
            onClick={() => setGlobalNotice(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      <div className="workbench">
        <aside
          className={`sidebar ${showSidebarOnMobile ? "" : "mobile-hidden"}`}
          aria-label="Database navigation"
        >
          <div className="sidebar-tabs" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={sidebarTab === "connections"}
              className={`sidebar-tab ${sidebarTab === "connections" ? "active" : ""}`}
              onClick={() => {
                setSidebarTab("connections");
                setMobileView("connections");
              }}
            >
              <Server size={13} aria-hidden="true" /> Connections
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={sidebarTab === "schema"}
              className={`sidebar-tab ${sidebarTab === "schema" ? "active" : ""}`}
              onClick={() => {
                setSidebarTab("schema");
                setMobileView("schema");
              }}
            >
              <Database size={13} aria-hidden="true" /> Schema
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={sidebarTab === "history"}
              className={`sidebar-tab ${sidebarTab === "history" ? "active" : ""}`}
              onClick={() => {
                setSidebarTab("history");
                setMobileView("history");
              }}
            >
              <History size={13} aria-hidden="true" /> Saved
            </button>
          </div>

          <div className="sidebar-body">
            {sidebarTab === "connections" && (
              <>
                {profiles.length === 0 ? (
                  <div className="empty-state" style={{ padding: 20 }}>
                    <Server size={24} aria-hidden="true" />
                    <p>
                      No connections yet. Add a MySQL, PostgreSQL, Redis, or
                      MongoDB connection to get started.
                    </p>
                    <button
                      type="button"
                      className="primary"
                      onClick={() => {
                        setEditingProfile(null);
                        setConnModalOpen(true);
                      }}
                    >
                      <Plus size={14} aria-hidden="true" /> Add Connection
                    </button>
                  </div>
                ) : (
                  profiles.map((p) => {
                    const isConnected = Boolean(activeStatuses[p.id]);
                    const isSelected = selectedProfileId === p.id;
                    const meta = ENGINE_META[p.engine];
                    return (
                      <div
                        key={p.id}
                        className={`profile-card ${isSelected ? "active" : ""}`}
                      >
                        <div className="profile-header">
                          <div className="profile-name-row">
                            <span
                              className="engine-badge"
                              style={{ background: meta.color }}
                            >
                              {meta.short}
                            </span>
                            <strong>{p.name}</strong>
                          </div>
                          <span
                            className={`status-dot ${isConnected ? "online" : ""}`}
                            title={isConnected ? "Connected" : "Disconnected"}
                          />
                        </div>

                        <div className="profile-meta">
                          {p.connectionUri
                            ? "Custom URI"
                            : `${p.host}:${p.port}${p.database ? ` / ${p.database}` : ""}`}
                        </div>

                        <div className="profile-actions">
                          {isConnected ? (
                            <>
                              <button
                                type="button"
                                className="primary"
                                onClick={() => {
                                  setSelectedProfileId(p.id);
                                  loadSchema(p.id);
                                  setMobileView("query");
                                }}
                              >
                                <Terminal size={13} aria-hidden="true" /> Open
                              </button>
                              <button
                                type="button"
                                onClick={() => handleDisconnect(p.id)}
                              >
                                <Unplug size={13} aria-hidden="true" /> Disconnect
                              </button>
                            </>
                          ) : (
                            <button
                              type="button"
                              className="primary"
                              disabled={connectingId === p.id}
                              onClick={() => handleConnect(p)}
                            >
                              <Plug size={13} aria-hidden="true" />
                              {connectingId === p.id ? "Connecting..." : "Connect"}
                            </button>
                          )}

                          <button
                            type="button"
                            className="ghost icon-btn"
                            aria-label={`Edit ${p.name}`}
                            onClick={() => {
                              setEditingProfile(p);
                              setConnModalOpen(true);
                            }}
                          >
                            <Edit3 size={14} aria-hidden="true" />
                          </button>
                          <button
                            type="button"
                            className="ghost icon-btn danger"
                            aria-label={`Delete ${p.name}`}
                            onClick={() => handleDeleteProfile(p.id)}
                          >
                            <Trash2 size={14} aria-hidden="true" />
                          </button>
                        </div>
                      </div>
                    );
                  })
                )}
              </>
            )}

            {sidebarTab === "schema" && (
              <SchemaExplorer
                schema={schema}
                loading={schemaLoading}
                onRefresh={() => {
                  if (selectedProfileId) loadSchema(selectedProfileId);
                }}
                onQuickQuery={handleQuickQuery}
                onSchemaAction={(act) => setSchemaAction(act)}
              />
            )}

            {sidebarTab === "history" && (
              <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
                <div>
                  <div className="profile-header" style={{ marginBottom: 6 }}>
                    <strong style={{ fontSize: 12 }}>
                      <Bookmark size={12} aria-hidden="true" /> Saved Queries (
                      {savedQueries.length})
                    </strong>
                  </div>
                  {savedQueries.length === 0 ? (
                    <div className="profile-meta">No saved queries yet.</div>
                  ) : (
                    savedQueries.map((sq) => (
                      <div
                        key={sq.id}
                        className="profile-card"
                        style={{ marginBottom: 6 }}
                      >
                        <div className="profile-header">
                          <strong>{sq.name}</strong>
                          <button
                            type="button"
                            className="ghost icon-btn danger"
                            aria-label={`Delete ${sq.name}`}
                            onClick={async () => {
                              const next = await api.deleteSavedQuery(sq.id);
                              setSavedQueries(next);
                            }}
                          >
                            <Trash2 size={13} aria-hidden="true" />
                          </button>
                        </div>
                        <code style={{ fontSize: 11.5 }}>{sq.query}</code>
                        <button
                          type="button"
                          onClick={() => {
                            setQueryText(sq.query);
                            setMobileView("query");
                          }}
                        >
                          Load into Editor
                        </button>
                      </div>
                    ))
                  )}
                </div>

                <div>
                  <div className="profile-header" style={{ marginBottom: 6 }}>
                    <strong style={{ fontSize: 12 }}>
                      <History size={12} aria-hidden="true" /> Recent History (
                      {history.length})
                    </strong>
                    {history.length > 0 && (
                      <button
                        type="button"
                        className="ghost"
                        style={{ minBlockSize: "auto", padding: "2px 6px", fontSize: 11 }}
                        onClick={async () => {
                          await api.clearQueryHistory();
                          setHistory([]);
                        }}
                      >
                        Clear
                      </button>
                    )}
                  </div>
                  {history.length === 0 ? (
                    <div className="profile-meta">No query history yet.</div>
                  ) : (
                    history.slice(0, 30).map((item) => (
                      <div
                        key={item.id}
                        className="profile-card"
                        style={{ marginBottom: 6 }}
                      >
                        <div className="profile-header">
                          <span className="profile-meta">
                            {item.profileName} • {item.executionTimeMs}ms
                          </span>
                          <span
                            style={{
                              fontSize: 11,
                              color: item.success
                                ? "var(--success)"
                                : "var(--danger)",
                            }}
                          >
                            {item.success ? "OK" : "ERR"}
                          </span>
                        </div>
                        <code style={{ fontSize: 11.5 }}>{item.query}</code>
                        <button
                          type="button"
                          onClick={() => {
                            setQueryText(item.query);
                            setMobileView("query");
                          }}
                        >
                          Reuse Query
                        </button>
                      </div>
                    ))
                  )}
                </div>
              </div>
            )}
          </div>
        </aside>

        <main
          className={`workspace ${showSidebarOnMobile ? "mobile-hidden" : ""}`}
        >
          <section className="editor-pane" aria-label="Query editor">
            <div className="editor-toolbar">
              <div className="toolbar-group">
                <button
                  type="button"
                  className="primary"
                  disabled={runningQuery || !activeStatus}
                  onClick={() => handleRunQuery()}
                >
                  <Play size={14} aria-hidden="true" />
                  {runningQuery ? "Running..." : "Run Query"}
                </button>
                <button
                  type="button"
                  disabled={!selectedProfile || !queryText.trim()}
                  onClick={handleSaveCurrentQuery}
                >
                  <Save size={14} aria-hidden="true" />
                  Save
                </button>
                {selectedProfile && (
                  <button
                    type="button"
                    onClick={() =>
                      setQueryText(ENGINE_META[selectedProfile.engine].sampleQuery)
                    }
                  >
                    <Sparkles size={14} aria-hidden="true" />
                    Sample
                  </button>
                )}
              </div>

              <div className="toolbar-group">
                {selectedProfile?.engine === "mongodb" && (
                  <input
                    aria-label="MongoDB database"
                    placeholder="Database"
                    value={targetDb}
                    onChange={(e) => setTargetDb(e.target.value)}
                    style={{ width: 140 }}
                  />
                )}
                <span className="profile-meta">
                  {selectedProfile
                    ? `${ENGINE_META[selectedProfile.engine].label} • Ctrl/⌘ + Enter`
                    : "Not connected"}
                </span>
              </div>
            </div>

            <textarea
              className="query-textarea"
              aria-label="Database query editor"
              placeholder={
                selectedProfile
                  ? ENGINE_META[selectedProfile.engine].sampleQuery
                  : "Connect to MySQL, PostgreSQL, Redis, or MongoDB to write queries..."
              }
              value={queryText}
              onChange={(e) => setQueryText(e.target.value)}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  handleRunQuery();
                }
              }}
            />
          </section>

          <ResultsViewer
            result={queryResult}
            error={queryError}
            running={runningQuery}
            editableSource={editableSource}
            onAddRow={() => {
              if (!queryResult) return;
              setRowEditorState({
                mode: "insert",
                columns: queryResult.columns,
              });
            }}
            onEditRow={(rowObj) => {
              if (!queryResult) return;
              setRowEditorState({
                mode: "update",
                columns: queryResult.columns,
                originalRow: rowObj,
              });
            }}
            onDeleteRow={handleDeleteRow}
          />
        </main>
      </div>

      {/* Mobile / iOS Bottom Navigation */}
      <nav className="mobile-nav" aria-label="Primary navigation">
        <button
          type="button"
          className={mobileView === "connections" ? "active" : ""}
          onClick={() => {
            setSidebarTab("connections");
            setMobileView("connections");
          }}
        >
          <Server size={18} aria-hidden="true" />
          Connections
        </button>
        <button
          type="button"
          className={mobileView === "schema" ? "active" : ""}
          onClick={() => {
            setSidebarTab("schema");
            setMobileView("schema");
          }}
        >
          <Database size={18} aria-hidden="true" />
          Schema
        </button>
        <button
          type="button"
          className={mobileView === "query" ? "active" : ""}
          onClick={() => setMobileView("query")}
        >
          <Terminal size={18} aria-hidden="true" />
          Query
        </button>
        <button
          type="button"
          className={mobileView === "history" ? "active" : ""}
          onClick={() => {
            setSidebarTab("history");
            setMobileView("history");
          }}
        >
          <History size={18} aria-hidden="true" />
          Saved
        </button>
      </nav>

      <ConnectionModal
        open={connModalOpen}
        initialProfile={editingProfile}
        onClose={() => setConnModalOpen(false)}
        onSaved={(updated) => setProfiles(updated)}
      />

      <ExportImportModal
        open={ioModalOpen}
        initialMode={ioInitialMode}
        profile={selectedProfile}
        schema={schema}
        activeDatabase={activeStatus?.activeDatabase ?? selectedProfile?.database}
        onClose={() => setIoModalOpen(false)}
        onImportComplete={() => {
          if (selectedProfileId) loadSchema(selectedProfileId);
        }}
      />

      <SchemaActionModal
        action={schemaAction}
        profile={selectedProfile}
        serverDatabases={schema?.serverDatabases ?? []}
        onClose={() => setSchemaAction(null)}
        onSuccess={(msg) => {
          setGlobalNotice(msg);
          if (selectedProfileId) loadSchema(selectedProfileId);
        }}
      />

      <RowEditorModal
        state={rowEditorState}
        profile={selectedProfile}
        source={editableSource}
        onClose={() => setRowEditorState(null)}
        onSaved={(msg) => {
          setGlobalNotice(msg);
          if (lastExecutedQuery) {
            handleRunQuery(lastExecutedQuery.query, lastExecutedQuery.database);
          }
        }}
      />
    </div>
  );
}
export default App;
