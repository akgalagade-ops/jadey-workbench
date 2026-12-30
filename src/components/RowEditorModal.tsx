import { useEffect, useId, useRef, useState } from "react";
import { Plus, Save, X } from "lucide-react";
import { api } from "../api";
import type { ConnectionProfile, EditableSource } from "../types";

export interface RowEditorState {
  mode: "insert" | "update";
  columns: string[];
  originalRow?: Record<string, unknown>;
}

interface RowEditorModalProps {
  state: RowEditorState | null;
  profile: ConnectionProfile | null;
  source: EditableSource | null;
  onClose: () => void;
  onSaved: (message: string) => void;
}

function serializeInputValue(val: unknown): string {
  if (val === null || val === undefined) return "";
  if (typeof val === "object") return JSON.stringify(val);
  return String(val);
}

function parseFieldValue(raw: string, isNull: boolean, original?: unknown): unknown {
  if (isNull) return null;
  if (typeof original === "boolean") {
    if (raw.toLowerCase() === "true") return true;
    if (raw.toLowerCase() === "false") return false;
  }
  if (typeof original === "number" && raw.trim() !== "" && !Number.isNaN(Number(raw))) {
    return Number(raw);
  }
  if (typeof original === "object" && original !== null) {
    try {
      return JSON.parse(raw);
    } catch {
      return raw;
    }
  }
  return raw;
}

export function RowEditorModal({
  state,
  profile,
  source,
  onClose,
  onSaved,
}: RowEditorModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  const [fields, setFields] = useState<
    Record<string, { value: string; isNull: boolean; omit: boolean }>
  >({});
  const [mongoJson, setMongoJson] = useState("{\n  \n}");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const isMongo = profile?.engine === "mongodb";

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;

    if (state && profile && source) {
      setError(null);
      setBusy(false);

      if (profile.engine === "mongodb") {
        setMongoJson(
          state.mode === "update" && state.originalRow
            ? JSON.stringify(state.originalRow, null, 2)
            : JSON.stringify({ name: "" }, null, 2)
        );
      } else {
        const next: Record<
          string,
          { value: string; isNull: boolean; omit: boolean }
        > = {};
        for (const col of state.columns) {
          if (state.mode === "update" && state.originalRow) {
            const orig = state.originalRow[col];
            next[col] = {
              value: serializeInputValue(orig),
              isNull: orig === null || orig === undefined,
              omit: false,
            };
          } else {
            next[col] = {
              value: "",
              isNull: false,
              omit: true, // Omit untouched columns on INSERT so DB defaults / SERIAL work
            };
          }
        }
        setFields(next);
      }

      if (!dialog.open) {
        dialog.showModal();
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [state, profile, source]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!state || !profile || !source) return;

    setBusy(true);
    setError(null);
    try {
      if (isMongo) {
        let parsed: Record<string, unknown>;
        try {
          parsed = JSON.parse(mongoJson);
          if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
            throw new Error("Document must be a JSON object");
          }
        } catch (parseErr) {
          setError(`Invalid JSON document: ${String(parseErr)}`);
          setBusy(false);
          return;
        }

        if (state.mode === "insert") {
          const msg = await api.insertRow({
            profileId: profile.id,
            database: source.database,
            table: source.table,
            values: parsed,
          });
          onSaved(msg);
          onClose();
        } else {
          const matchValues: Record<string, unknown> =
            state.originalRow && "_id" in state.originalRow
              ? { _id: state.originalRow._id }
              : state.originalRow ?? {};
          const msg = await api.updateRow({
            profileId: profile.id,
            database: source.database,
            table: source.table,
            matchValues,
            newValues: parsed,
          });
          onSaved(msg);
          onClose();
        }
        return;
      }

      if (state.mode === "insert") {
        const values: Record<string, unknown> = {};
        for (const col of state.columns) {
          const f = fields[col];
          if (!f || f.omit) continue;
          values[col] = f.isNull ? null : f.value;
        }
        const msg = await api.insertRow({
          profileId: profile.id,
          database: source.database,
          schema: source.schema,
          table: source.table,
          values,
        });
        onSaved(msg);
        onClose();
      } else {
        const orig = state.originalRow ?? {};
        const newValues: Record<string, unknown> = {};
        for (const col of state.columns) {
          const f = fields[col];
          if (!f) continue;
          const nextVal = parseFieldValue(f.value, f.isNull, orig[col]);
          const origSerialized = serializeInputValue(orig[col]);
          const origWasNull = orig[col] === null || orig[col] === undefined;
          if (f.isNull !== origWasNull || (!f.isNull && f.value !== origSerialized)) {
            newValues[col] = nextVal;
          }
        }

        if (Object.keys(newValues).length === 0) {
          setError("No column values were changed.");
          setBusy(false);
          return;
        }

        const matchValues: Record<string, unknown> = {};
        const pks = source.primaryKeys.filter((k) => k in orig);
        if (pks.length > 0) {
          for (const pk of pks) matchValues[pk] = orig[pk];
        } else {
          for (const col of state.columns) {
            if (col in orig) matchValues[col] = orig[col];
          }
        }

        const msg = await api.updateRow({
          profileId: profile.id,
          database: source.database,
          schema: source.schema,
          table: source.table,
          matchValues,
          newValues,
        });
        onSaved(msg);
        onClose();
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const targetLabel = source
    ? source.schema
      ? `${source.schema}.${source.table}`
      : source.table
    : "";

  return (
    <dialog
      ref={dialogRef}
      className="app-dialog"
      style={{ width: "min(640px, calc(100vw - 24px))" }}
      aria-labelledby={titleId}
      onClose={onClose}
    >
      <div className="dialog-header">
        <h1 id={titleId}>
          {state?.mode === "insert"
            ? isMongo
              ? `Add Document — ${targetLabel}`
              : `Add Row — ${targetLabel}`
            : isMongo
              ? `Edit Document — ${targetLabel}`
              : `Edit Row — ${targetLabel}`}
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

      {state && profile && source && (
        <form onSubmit={handleSubmit} style={{ display: "contents" }}>
          <div className="dialog-body">
            {isMongo ? (
              <div className="form-field">
                <label htmlFor="mongo-doc-editor">JSON Document</label>
                <textarea
                  id="mongo-doc-editor"
                  autoFocus
                  className="code-input"
                  rows={12}
                  value={mongoJson}
                  onChange={(e) => setMongoJson(e.target.value)}
                />
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                {state.mode === "insert" && (
                  <p className="profile-meta" style={{ margin: 0 }}>
                    Leave a field blank to use its database default (such as SERIAL / AUTO_INCREMENT), or check NULL to explicitly insert NULL.
                  </p>
                )}
                {state.columns.map((col, idx) => {
                  const f = fields[col] ?? {
                    value: "",
                    isNull: false,
                    omit: state.mode === "insert",
                  };
                  const isPk = source.primaryKeys.includes(col);
                  return (
                    <div
                      key={col}
                      style={{
                        display: "grid",
                        gridTemplateColumns: "150px 1fr auto",
                        gap: 8,
                        alignItems: "center",
                      }}
                    >
                      <label
                        htmlFor={`row-col-${idx}`}
                        style={{
                          fontSize: 12.5,
                          fontWeight: 600,
                          overflowWrap: "anywhere",
                        }}
                      >
                        {isPk ? "🔑 " : ""}
                        {col}
                      </label>
                      <input
                        id={`row-col-${idx}`}
                        autoFocus={idx === 0}
                        disabled={f.isNull}
                        placeholder={
                          f.isNull
                            ? "NULL"
                            : state.mode === "insert"
                              ? "(default)"
                              : ""
                        }
                        value={f.isNull ? "" : f.value}
                        onChange={(e) =>
                          setFields((prev) => ({
                            ...prev,
                            [col]: {
                              value: e.target.value,
                              isNull: false,
                              omit:
                                state.mode === "insert" &&
                                e.target.value === "",
                            },
                          }))
                        }
                      />
                      <label
                        className="checkbox-label"
                        style={{ fontSize: 12, gap: 4 }}
                      >
                        <input
                          type="checkbox"
                          checked={f.isNull}
                          onChange={(e) =>
                            setFields((prev) => ({
                              ...prev,
                              [col]: {
                                value: f.value,
                                isNull: e.target.checked,
                                omit: false,
                              },
                            }))
                          }
                        />
                        NULL
                      </label>
                    </div>
                  );
                })}
              </div>
            )}

            {error && (
              <div className="banner error" role="alert" style={{ margin: 0 }}>
                <pre className="error-pre">{error}</pre>
              </div>
            )}
          </div>

          <div className="dialog-footer">
            <button type="button" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="primary" disabled={busy}>
              {state.mode === "insert" ? (
                <Plus size={15} aria-hidden="true" />
              ) : (
                <Save size={15} aria-hidden="true" />
              )}
              {busy
                ? "Saving..."
                : state.mode === "insert"
                  ? isMongo
                    ? "Insert Document"
                    : "Insert Row"
                  : isMongo
                    ? "Update Document"
                    : "Update Row"}
            </button>
          </div>
        </form>
      )}
    </dialog>
  );
}
