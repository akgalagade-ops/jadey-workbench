import { useEffect, useId, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Download, FileUp, FolderOpen, StopCircle, Upload, X } from "lucide-react";
import {
  api,
  isMobileViewport,
  pickOpenPath,
  pickSavePath,
  triggerBase64Download,
  triggerTextDownload,
} from "../api";
import {
  ENGINE_META,
  type ConnectionProfile,
  type DataFormat,
  type ExportProgress,
  type SchemaOverview,
} from "../types";

interface ExportImportModalProps {
  open: boolean;
  initialMode: "export" | "import";
  profile: ConnectionProfile | null;
  schema: SchemaOverview | null;
  activeDatabase?: string;
  onClose: () => void;
  onImportComplete: () => void;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function ExportImportModal({
  open,
  initialMode,
  profile,
  schema,
  activeDatabase,
  onClose,
  onImportComplete,
}: ExportImportModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const activeExportIdRef = useRef<string | null>(null);
  const titleId = useId();

  const [mode, setMode] = useState<"export" | "import">(initialMode);
  const [format, setFormat] = useState<DataFormat>("json");
  const [database, setDatabase] = useState(activeDatabase ?? "");
  const [target, setTarget] = useState("");
  const [selectedTargets, setSelectedTargets] = useState<string[]>([]);
  const [targetFilter, setTargetFilter] = useState("");

  // Export options
  const [includeSchema, setIncludeSchema] = useState(true);
  const [includeData, setIncludeData] = useState(true);
  const [dropTable, setDropTable] = useState(false);
  const [wrapInTransaction, setWrapInTransaction] = useState(true);
  const [batchSize, setBatchSize] = useState("500");
  const [compress, setCompress] = useState(false);
  const [whereClause, setWhereClause] = useState("");
  const [rowLimit, setRowLimit] = useState("");

  // Import options
  const [createIfMissing, setCreateIfMissing] = useState(true);
  const [importFilePath, setImportFilePath] = useState<string | null>(null);
  const [importContent, setImportContent] = useState("");

  // Runtime state
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [progress, setProgress] = useState<ExportProgress | null>(null);
  const [status, setStatus] = useState<{ ok: boolean; text: string } | null>(null);

  const supportsSql = profile ? ENGINE_META[profile.engine].supportsSql : false;
  const isRedis = profile?.engine === "redis";

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open) {
      setMode(initialMode);
      setFormat(supportsSql ? "sql" : "json");
      setDatabase(activeDatabase ?? profile?.database ?? "");
      setTarget("");
      setSelectedTargets([]);
      setTargetFilter("");
      setIncludeSchema(true);
      setIncludeData(true);
      setDropTable(false);
      setWrapInTransaction(true);
      setBatchSize("500");
      setCompress(false);
      setWhereClause("");
      setRowLimit("");
      setImportFilePath(null);
      setImportContent("");
      setProgress(null);
      setCancelling(false);
      setStatus(null);
      if (!dialog.open) {
        dialog.showModal();
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open, initialMode, supportsSql, activeDatabase, profile?.database]);

  useEffect(() => {
    if (!open) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen<ExportProgress>("export-progress", (event) => {
      if (cancelled) return;
      if (
        activeExportIdRef.current &&
        event.payload.exportId !== activeExportIdRef.current
      ) {
        return;
      }
      setProgress(event.payload);
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // Event listener unavailable outside Tauri runtime
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [open]);

  const availableEntities = useMemo(() => {
    if (!schema) return [];
    return schema.databases.flatMap((db) =>
      db.entities
        .filter((e) => e.entityType !== "view")
        .map((e) => ({
          db: db.name,
          name: e.name,
          rowCount: e.rowCount,
          qualified:
            profile?.engine === "postgres" && db.name.includes(".")
              ? `${db.name.split(".").slice(1).join(".")}.${e.name}`
              : e.name,
        }))
    );
  }, [schema, profile?.engine]);

  const filteredEntities = useMemo(() => {
    const q = targetFilter.trim().toLowerCase();
    if (!q) return availableEntities;
    return availableEntities.filter((item) =>
      item.qualified.toLowerCase().includes(q)
    );
  }, [availableEntities, targetFilter]);

  const effectiveTargets = useMemo(() => {
    if (isRedis) {
      return target.trim() ? [target.trim()] : [];
    }
    if (selectedTargets.length > 0) {
      return selectedTargets;
    }
    return target.trim() ? [target.trim()] : [];
  }, [isRedis, selectedTargets, target]);

  const willBeMultiCsvZip =
    !isRedis &&
    format === "csv" &&
    (effectiveTargets.length > 1 ||
      (effectiveTargets.length === 0 && availableEntities.length > 1));

  const toggleTarget = (qualified: string) => {
    setSelectedTargets((prev) =>
      prev.includes(qualified)
        ? prev.filter((item) => item !== qualified)
        : [...prev, qualified]
    );
  };

  const handleCancelExport = async () => {
    const id = activeExportIdRef.current;
    if (!id) return;
    setCancelling(true);
    try {
      await api.cancelExport(id);
    } catch {
      // Ignore if already finished
    }
  };

  const handleExport = async () => {
    if (!profile) return;
    if (supportsSql && format === "sql" && !includeSchema && !includeData) {
      setStatus({
        ok: false,
        text: "Enable at least one of 'Include schema' or 'Include data'.",
      });
      return;
    }

    const parsedLimit = rowLimit.trim() ? Number(rowLimit.trim()) : undefined;
    if (
      parsedLimit !== undefined &&
      (!Number.isInteger(parsedLimit) || parsedLimit < 0)
    ) {
      setStatus({
        ok: false,
        text: "Row limit must be a non-negative integer.",
      });
      return;
    }

    const parsedBatch = batchSize.trim() ? Number(batchSize.trim()) : undefined;
    if (
      parsedBatch !== undefined &&
      (!Number.isInteger(parsedBatch) || parsedBatch < 1)
    ) {
      setStatus({
        ok: false,
        text: "Batch size must be a positive integer.",
      });
      return;
    }

    const baseName = (database.trim() || profile.name).replace(/\s+/g, "_");
    const targetSuffix =
      effectiveTargets.length === 1
        ? `_${effectiveTargets[0].replace(/[^a-zA-Z0-9._-]/g, "_")}`
        : "";
    const suggested = willBeMultiCsvZip
      ? `${baseName}${targetSuffix}_export.zip`
      : compress
        ? `${baseName}${targetSuffix}_export.${format}.gz`
        : `${baseName}${targetSuffix}_export.${format}`;

    let outputPath: string | undefined;
    if (!isMobileViewport()) {
      const picked = await pickSavePath(suggested, format, {
        isZip: willBeMultiCsvZip,
        compress,
      });
      if (picked.status === "cancelled") {
        // User canceled the Save dialog — abort cleanly instead of falling back to download
        return;
      }
      if (picked.status === "selected") {
        outputPath = picked.path;
      }
    }

    const exportId =
      typeof crypto !== "undefined" && "randomUUID" in crypto
        ? crypto.randomUUID()
        : `exp_${Date.now()}`;
    activeExportIdRef.current = exportId;

    setBusy(true);
    setCancelling(false);
    setProgress(null);
    setStatus(null);

    try {
      const res = await api.exportDatabase({
        profileId: profile.id,
        exportId,
        database: database.trim() || undefined,
        targets: effectiveTargets,
        format,
        outputPath,
        includeSchema,
        includeData,
        dropTable,
        wrapInTransaction,
        batchSize: parsedBatch,
        compress: willBeMultiCsvZip ? false : compress,
        whereClause: whereClause.trim() || undefined,
        rowLimit: parsedLimit,
      });

      const warnSuffix =
        res.warnings && res.warnings.length > 0
          ? ` Warnings: ${res.warnings.join("; ")}`
          : "";

      if (res.contentBase64) {
        const mime = res.suggestedFilename.endsWith(".zip")
          ? "application/zip"
          : "application/gzip";
        triggerBase64Download(res.suggestedFilename, res.contentBase64, mime);
        setStatus({
          ok: true,
          text: `Exported ${res.recordsExported.toLocaleString()} record(s) (${formatBytes(res.bytesWritten)}) as ${res.suggestedFilename}.${warnSuffix}`,
        });
      } else if (res.content !== undefined && res.content !== null) {
        triggerTextDownload(res.suggestedFilename, res.content);
        setStatus({
          ok: true,
          text: `Exported ${res.recordsExported.toLocaleString()} record(s) (${formatBytes(res.bytesWritten)}) as ${res.suggestedFilename}.${warnSuffix}`,
        });
      } else {
        setStatus({
          ok: true,
          text: `Saved ${res.recordsExported.toLocaleString()} record(s) (${formatBytes(res.bytesWritten)}) to ${res.outputPath}.${warnSuffix}`,
        });
      }
    } catch (err) {
      setStatus({ ok: false, text: String(err) });
    } finally {
      activeExportIdRef.current = null;
      setBusy(false);
      setCancelling(false);
    }
  };

  const handlePickDesktopFile = async () => {
    const path = await pickOpenPath(format);
    if (path) {
      setImportFilePath(path);
      setImportContent("");
    }
  };

  const handleFileInput = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    const text = await file.text();
    setImportContent(text);
    setImportFilePath(file.name);
  };

  const handleImport = async () => {
    if (!profile) return;
    if (!importFilePath && !importContent.trim()) {
      setStatus({
        ok: false,
        text: "Choose a file or paste data to import.",
      });
      return;
    }
    setBusy(true);
    setStatus(null);
    try {
      const res = await api.importDatabase({
        profileId: profile.id,
        database: database.trim() || undefined,
        target: target.trim() || undefined,
        format,
        inputPath: importContent.trim() ? undefined : importFilePath ?? undefined,
        content: importContent.trim() ? importContent : undefined,
        createIfMissing,
      });
      const warnSuffix =
        res.warnings.length > 0 ? ` Warnings: ${res.warnings.join("; ")}` : "";
      setStatus({
        ok: true,
        text: `Imported ${res.recordsImported} record(s) (${res.statementsExecuted} statement(s)) in ${res.executionTimeMs}ms.${warnSuffix}`,
      });
      onImportComplete();
    } catch (err) {
      setStatus({ ok: false, text: String(err) });
    } finally {
      setBusy(false);
    }
  };

  const formats: DataFormat[] = supportsSql
    ? ["sql", "json", "ndjson", "csv"]
    : ["json", "ndjson", "csv"];

  const progressPct =
    progress && progress.targetsTotal > 0
      ? Math.min(
          100,
          Math.round((progress.targetsCompleted / progress.targetsTotal) * 100)
        )
      : 0;

  return (
    <dialog
      ref={dialogRef}
      className="app-dialog"
      aria-labelledby={titleId}
      onClose={onClose}
    >
      <div className="dialog-header">
        <h1 id={titleId}>
          Export &amp; Import — {profile ? profile.name : "No Connection"}
        </h1>
        <button
          type="button"
          className="ghost icon-btn"
          aria-label="Close dialog"
          disabled={busy}
          onClick={onClose}
        >
          <X size={18} aria-hidden="true" />
        </button>
      </div>

      <div className="dialog-body">
        <div className="segmented" role="tablist" aria-label="Transfer mode">
          <button
            type="button"
            role="tab"
            aria-selected={mode === "export"}
            className={mode === "export" ? "active" : ""}
            disabled={busy}
            onClick={() => {
              setMode("export");
              setStatus(null);
            }}
          >
            <Download size={14} aria-hidden="true" /> Export Database
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "import"}
            className={mode === "import" ? "active" : ""}
            disabled={busy}
            onClick={() => {
              setMode("import");
              setStatus(null);
            }}
          >
            <Upload size={14} aria-hidden="true" /> Import Data
          </button>
        </div>

        <div className="form-grid">
          <div className="form-field">
            <label htmlFor="io-format">Format</label>
            <select
              id="io-format"
              value={format}
              disabled={busy}
              onChange={(e) => setFormat(e.target.value as DataFormat)}
            >
              {formats.map((f) => (
                <option key={f} value={f}>
                  {f === "sql"
                    ? "SQL Dump (.sql)"
                    : f === "json"
                      ? "JSON (.json)"
                      : f === "ndjson"
                        ? "NDJSON (.ndjson)"
                        : "CSV (.csv / .zip)"}
                </option>
              ))}
            </select>
          </div>

          <div className="form-field">
            <label htmlFor="io-db">Database</label>
            <input
              id="io-db"
              placeholder="Active database"
              value={database}
              disabled={busy}
              onChange={(e) => setDatabase(e.target.value)}
            />
          </div>

          {mode === "export" && !isRedis && availableEntities.length > 0 ? (
            <div className="form-field full">
              <div className="target-picker-header">
                <label htmlFor="io-target-filter">
                  {ENGINE_META[profile!.engine].entityPlural} (
                  {selectedTargets.length === 0
                    ? `All ${availableEntities.length}`
                    : `${selectedTargets.length} selected`}
                  )
                </label>
                <div className="toolbar-group">
                  <button
                    type="button"
                    className="ghost"
                    style={{ minBlockSize: 24, padding: "0 6px", fontSize: 12 }}
                    disabled={busy}
                    onClick={() =>
                      setSelectedTargets(filteredEntities.map((e) => e.qualified))
                    }
                  >
                    Select All
                  </button>
                  <button
                    type="button"
                    className="ghost"
                    style={{ minBlockSize: 24, padding: "0 6px", fontSize: 12 }}
                    disabled={busy || selectedTargets.length === 0}
                    onClick={() => setSelectedTargets([])}
                  >
                    Clear (All)
                  </button>
                </div>
              </div>
              <input
                id="io-target-filter"
                placeholder={`Filter ${ENGINE_META[profile!.engine].entityPlural.toLowerCase()}...`}
                value={targetFilter}
                disabled={busy}
                onChange={(e) => setTargetFilter(e.target.value)}
              />
              <div className="target-picker-list" role="group" aria-label="Tables to export">
                {filteredEntities.map((item) => {
                  const checked = selectedTargets.includes(item.qualified);
                  return (
                    <label key={`${item.db}-${item.name}`} className="target-picker-item">
                      <input
                        type="checkbox"
                        checked={checked}
                        disabled={busy}
                        onChange={() => toggleTarget(item.qualified)}
                      />
                      <span className="target-picker-name">{item.qualified}</span>
                      {item.rowCount !== undefined && item.rowCount !== null && (
                        <span className="profile-meta">
                          ~{item.rowCount.toLocaleString()}
                        </span>
                      )}
                    </label>
                  );
                })}
              </div>
            </div>
          ) : (
            <div className="form-field full">
              <label htmlFor="io-target">
                {isRedis
                  ? "Key Pattern (optional, default *)"
                  : mode === "export"
                    ? "Table / Collection (leave blank to export entire database)"
                    : "Target Table / Collection (required for CSV or single-array JSON)"}
              </label>
              <input
                id="io-target"
                list="entity-suggestions"
                placeholder={
                  isRedis
                    ? "user:*"
                    : format === "csv"
                      ? "users"
                      : "(all tables / collections)"
                }
                value={target}
                disabled={busy}
                onChange={(e) => setTarget(e.target.value)}
              />
              <datalist id="entity-suggestions">
                {availableEntities.map((item) => (
                  <option
                    key={`${item.db}-${item.name}`}
                    value={item.qualified}
                  />
                ))}
              </datalist>
            </div>
          )}
        </div>

        {mode === "export" && (
          <>
            {supportsSql && format === "sql" && (
              <div className="export-options-grid">
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={includeSchema}
                    disabled={busy}
                    onChange={(e) => setIncludeSchema(e.target.checked)}
                  />
                  Include schema (DDL, keys, indexes)
                </label>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={includeData}
                    disabled={busy}
                    onChange={(e) => setIncludeData(e.target.checked)}
                  />
                  Include row data (INSERTs)
                </label>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={dropTable}
                    disabled={busy}
                    onChange={(e) => setDropTable(e.target.checked)}
                  />
                  Add DROP TABLE IF EXISTS
                </label>
                <label className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={wrapInTransaction}
                    disabled={busy}
                    onChange={(e) => setWrapInTransaction(e.target.checked)}
                  />
                  Wrap in transaction
                </label>
              </div>
            )}

            <div className="form-grid">
              {!isRedis && (
                <div className="form-field">
                  <label htmlFor="io-where">
                    {profile?.engine === "mongodb"
                      ? "Filter JSON (optional)"
                      : "WHERE Filter (optional)"}
                  </label>
                  <input
                    id="io-where"
                    placeholder={
                      profile?.engine === "mongodb"
                        ? '{"active": true}'
                        : "created_at >= '2025-01-01'"
                    }
                    value={whereClause}
                    disabled={busy}
                    onChange={(e) => setWhereClause(e.target.value)}
                  />
                </div>
              )}

              <div className="form-field">
                <label htmlFor="io-limit">
                  {isRedis ? "Max Keys (optional)" : "Row Limit per Table (optional)"}
                </label>
                <input
                  id="io-limit"
                  type="number"
                  min={0}
                  placeholder="Unlimited"
                  value={rowLimit}
                  disabled={busy}
                  onChange={(e) => setRowLimit(e.target.value)}
                />
              </div>

              {supportsSql && format === "sql" && includeData && (
                <div className="form-field">
                  <label htmlFor="io-batch">INSERT Batch Size</label>
                  <input
                    id="io-batch"
                    type="number"
                    min={1}
                    max={5000}
                    value={batchSize}
                    disabled={busy}
                    onChange={(e) => setBatchSize(e.target.value)}
                  />
                </div>
              )}
            </div>

            {willBeMultiCsvZip ? (
              <div className="profile-meta">
                Multiple tables selected for CSV — output will be packaged as a
                compressed <strong>.zip</strong> archive (one CSV per table).
              </div>
            ) : (
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={compress}
                  disabled={busy}
                  onChange={(e) => setCompress(e.target.checked)}
                />
                Compress output with Gzip (.gz)
              </label>
            )}

            {busy && progress && (
              <div className="export-progress-box">
                <div className="export-progress-meta">
                  <span>
                    {progress.phase === "preparing"
                      ? "Preparing export..."
                      : progress.phase === "finalizing"
                        ? "Finalizing output..."
                        : progress.currentTarget
                          ? `Exporting ${progress.currentTarget}`
                          : "Exporting..."}
                  </span>
                  <span>
                    {progress.recordsExported.toLocaleString()} records •{" "}
                    {formatBytes(progress.bytesWritten)}
                  </span>
                </div>
                <div className="progress-track">
                  <div
                    className="progress-fill"
                    style={{
                      width: `${progress.targetsTotal > 0 ? Math.max(8, progressPct) : 50}%`,
                    }}
                  />
                </div>
              </div>
            )}
          </>
        )}

        {mode === "import" && (
          <>
            {supportsSql && format !== "sql" && (
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={createIfMissing}
                  onChange={(e) => setCreateIfMissing(e.target.checked)}
                />
                Create target table automatically if missing
              </label>
            )}

            <div className="toolbar-group">
              {!isMobileViewport() && (
                <button type="button" onClick={handlePickDesktopFile}>
                  <FolderOpen size={15} aria-hidden="true" />
                  Choose Local File
                </button>
              )}
              <button
                type="button"
                onClick={() => fileInputRef.current?.click()}
              >
                <FileUp size={15} aria-hidden="true" />
                {isMobileViewport()
                  ? "Choose from Files"
                  : "Load File into Buffer"}
              </button>
              <input
                ref={fileInputRef}
                type="file"
                accept=".sql,.json,.ndjson,.jsonl,.csv,.txt"
                style={{ display: "none" }}
                onChange={handleFileInput}
              />
              {importFilePath && (
                <span className="profile-meta">{importFilePath}</span>
              )}
            </div>

            <div className="form-field">
              <label htmlFor="io-paste">
                Or paste {format.toUpperCase()} content directly
              </label>
              <textarea
                id="io-paste"
                className="code-input"
                rows={6}
                placeholder={`Paste ${format.toUpperCase()} payload here...`}
                value={importContent}
                onChange={(e) => setImportContent(e.target.value)}
              />
            </div>
          </>
        )}

        {status && (
          <div
            className={`banner ${status.ok ? "success" : "error"}`}
            style={{ margin: 0 }}
          >
            {status.text}
          </div>
        )}
      </div>

      <div className="dialog-footer">
        {busy && mode === "export" ? (
          <button
            type="button"
            className="danger"
            disabled={cancelling}
            onClick={handleCancelExport}
          >
            <StopCircle size={15} aria-hidden="true" />
            {cancelling ? "Cancelling..." : "Cancel Export"}
          </button>
        ) : (
          <button type="button" disabled={busy} onClick={onClose}>
            Close
          </button>
        )}

        {mode === "export" ? (
          <button
            type="button"
            className="primary"
            disabled={busy || !profile}
            onClick={handleExport}
          >
            <Download size={15} aria-hidden="true" />
            {busy ? "Exporting..." : "Export Now"}
          </button>
        ) : (
          <button
            type="button"
            className="primary"
            disabled={busy || !profile}
            onClick={handleImport}
          >
            <Upload size={15} aria-hidden="true" />
            {busy ? "Importing..." : "Import Now"}
          </button>
        )}
      </div>
    </dialog>
  );
}
