import { useId, useMemo, useState } from "react";
import {
  AlertCircle,
  ArrowDownUp,
  Check,
  Copy,
  Download,
  Edit3,
  Plus,
  Terminal,
  Trash2,
} from "lucide-react";
import { triggerTextDownload } from "../api";
import type { EditableSource, QueryResult } from "../types";

interface ResultsViewerProps {
  result: QueryResult | null;
  error: string | null;
  running: boolean;
  editableSource: EditableSource | null;
  onAddRow?: () => void;
  onEditRow?: (rowObj: Record<string, unknown>) => void;
  onDeleteRow?: (rowObj: Record<string, unknown>) => void;
}

function formatCell(val: unknown): { text: string; className?: string } {
  if (val === null || val === undefined) {
    return { text: "NULL", className: "cell-null" };
  }
  if (typeof val === "boolean") {
    return { text: String(val), className: "cell-bool" };
  }
  if (typeof val === "number") {
    return { text: String(val), className: "cell-num" };
  }
  if (typeof val === "object") {
    return { text: JSON.stringify(val) };
  }
  return { text: String(val) };
}

function escapeCsvCell(val: unknown): string {
  const str =
    val === null || val === undefined
      ? ""
      : typeof val === "object"
        ? JSON.stringify(val)
        : String(val);
  if (/[",\n\r]/.test(str)) {
    return `"${str.replace(/"/g, '""')}"`;
  }
  return str;
}

export function ResultsViewer({
  result,
  error,
  running,
  editableSource,
  onAddRow,
  onEditRow,
  onDeleteRow,
}: ResultsViewerProps) {
  const captionId = useId();
  const [sortCol, setSortCol] = useState<number | null>(null);
  const [sortAsc, setSortAsc] = useState(true);
  const [copied, setCopied] = useState(false);
  const [copiedErr, setCopiedErr] = useState(false);

  const sortedRows = useMemo(() => {
    if (!result || sortCol === null) return result?.rows ?? [];
    const copy = [...result.rows];
    copy.sort((a, b) => {
      const av = a[sortCol];
      const bv = b[sortCol];
      if (av === bv) return 0;
      if (av === null || av === undefined) return 1;
      if (bv === null || bv === undefined) return -1;
      if (typeof av === "number" && typeof bv === "number") {
        return sortAsc ? av - bv : bv - av;
      }
      return sortAsc
        ? String(av).localeCompare(String(bv))
        : String(bv).localeCompare(String(av));
    });
    return copy;
  }, [result, sortCol, sortAsc]);

  const handleSort = (idx: number) => {
    if (sortCol === idx) {
      setSortAsc(!sortAsc);
    } else {
      setSortCol(idx);
      setSortAsc(true);
    }
  };

  const rowToObject = (row: unknown[]): Record<string, unknown> => {
    const obj: Record<string, unknown> = {};
    if (!result) return obj;
    result.columns.forEach((col, i) => {
      obj[col] = row[i] ?? null;
    });
    return obj;
  };

  const handleExportCsv = () => {
    if (!result) return;
    const header = result.columns.map(escapeCsvCell).join(",");
    const lines = sortedRows.map((row) => row.map(escapeCsvCell).join(","));
    triggerTextDownload("query_results.csv", [header, ...lines].join("\n"));
  };

  const handleExportJson = () => {
    if (!result) return;
    if (result.kind === "documents") {
      triggerTextDownload(
        "query_results.json",
        JSON.stringify(result.documents, null, 2)
      );
      return;
    }
    const objs = sortedRows.map(rowToObject);
    triggerTextDownload("query_results.json", JSON.stringify(objs, null, 2));
  };

  const handleCopyJson = async () => {
    if (!result) return;
    const payload =
      result.kind === "documents"
        ? JSON.stringify(result.documents, null, 2)
        : JSON.stringify(sortedRows.map(rowToObject), null, 2);
    await navigator.clipboard.writeText(payload);
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };

  const handleCopyError = async () => {
    if (!error) return;
    await navigator.clipboard.writeText(error);
    setCopiedErr(true);
    setTimeout(() => setCopiedErr(false), 1500);
  };

  if (running) {
    return (
      <div className="results-pane">
        <div className="empty-state">
          <Terminal size={28} aria-hidden="true" />
          <p>Executing query...</p>
        </div>
      </div>
    );
  }

  if (error) {
    return (
      <div className="results-pane" style={{ overflowY: "auto" }}>
        <div className="banner error" role="alert">
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
              marginBottom: 8,
            }}
          >
            <strong style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
              <AlertCircle size={16} aria-hidden="true" />
              Query Execution Error
            </strong>
            <button type="button" onClick={handleCopyError}>
              {copiedErr ? (
                <Check size={14} aria-hidden="true" />
              ) : (
                <Copy size={14} aria-hidden="true" />
              )}
              {copiedErr ? "Copied" : "Copy Full Error"}
            </button>
          </div>
          <pre className="error-pre">{error}</pre>
        </div>
      </div>
    );
  }

  if (!result) {
    return (
      <div className="results-pane">
        <div className="empty-state">
          <Terminal size={28} aria-hidden="true" />
          <p>Run a query (Ctrl/Cmd + Enter) to inspect results here.</p>
        </div>
      </div>
    );
  }

  const canEditTable = Boolean(editableSource && result.kind === "table");
  const canEditDocs = Boolean(editableSource && result.kind === "documents");

  return (
    <div className="results-pane">
      <div className="results-header">
        <div>
          <strong>{result.message ?? "Completed"}</strong> •{" "}
          {result.executionTimeMs} ms
          {editableSource && (
            <span style={{ marginLeft: 8, color: "var(--accent)" }}>
              • Editing{" "}
              {editableSource.schema
                ? `${editableSource.schema}.${editableSource.table}`
                : editableSource.table}
            </span>
          )}
        </div>
        <div className="toolbar-group">
          {editableSource && onAddRow && (
            <button type="button" className="primary" onClick={onAddRow}>
              <Plus size={14} aria-hidden="true" />
              {result.kind === "documents" ? "Add Document" : "Add Row"}
            </button>
          )}
          {(result.rows.length > 0 || result.documents.length > 0) && (
            <>
              <button type="button" onClick={handleCopyJson}>
                {copied ? (
                  <Check size={14} aria-hidden="true" />
                ) : (
                  <Copy size={14} aria-hidden="true" />
                )}
                {copied ? "Copied" : "Copy JSON"}
              </button>
              <button type="button" onClick={handleExportJson}>
                <Download size={14} aria-hidden="true" /> JSON
              </button>
              {result.columns.length > 0 && (
                <button type="button" onClick={handleExportCsv}>
                  <Download size={14} aria-hidden="true" /> CSV
                </button>
              )}
            </>
          )}
        </div>
      </div>

      {result.kind === "command_output" && (
        <div className="banner success">
          {result.message ?? "Statement executed successfully."}
        </div>
      )}

      {result.kind === "documents" && (
        <div className="doc-list">
          {result.documents.length === 0 ? (
            <div className="empty-state">No documents returned.</div>
          ) : (
            result.documents.map((doc, idx) => (
              <div key={idx} className="doc-card">
                {canEditDocs &&
                  Boolean(doc) &&
                  typeof doc === "object" &&
                  !Array.isArray(doc) && (
                    <div
                      style={{
                        display: "flex",
                        justifyContent: "flex-end",
                        gap: 6,
                        marginBottom: 8,
                      }}
                    >
                      {onEditRow && (
                        <button
                          type="button"
                          onClick={() =>
                            onEditRow(doc as Record<string, unknown>)
                          }
                        >
                          <Edit3 size={13} aria-hidden="true" /> Edit
                        </button>
                      )}
                      {onDeleteRow && (
                        <button
                          type="button"
                          className="danger"
                          onClick={() =>
                            onDeleteRow(doc as Record<string, unknown>)
                          }
                        >
                          <Trash2 size={13} aria-hidden="true" /> Delete
                        </button>
                      )}
                    </div>
                  )}
                <pre style={{ margin: 0, overflowX: "auto" }}>
                  {JSON.stringify(doc, null, 2)}
                </pre>
              </div>
            ))
          )}
        </div>
      )}

      {(result.kind === "table" || result.kind === "key_value") && (
        <div
          className="table-wrapper"
          tabIndex={0}
          role="region"
          aria-labelledby={captionId}
        >
          <table className="data-table">
            <caption id={captionId}>Query result set</caption>
            <thead>
              <tr>
                {canEditTable && <th style={{ width: 92 }}>Actions</th>}
                {result.columns.map((col, idx) => (
                  <th key={`${col}-${idx}`}>
                    <button
                      type="button"
                      className="ghost"
                      style={{
                        padding: 0,
                        minBlockSize: "auto",
                        fontWeight: 600,
                      }}
                      onClick={() => handleSort(idx)}
                      aria-label={`Sort by ${col}`}
                    >
                      {col}
                      <ArrowDownUp size={12} aria-hidden="true" />
                    </button>
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {sortedRows.map((row, rIdx) => {
                const rowObj = rowToObject(row);
                return (
                  <tr
                    key={rIdx}
                    onDoubleClick={() => {
                      if (canEditTable && onEditRow) onEditRow(rowObj);
                    }}
                  >
                    {canEditTable && (
                      <td data-label="Actions" style={{ padding: "4px 6px" }}>
                        <div style={{ display: "inline-flex", gap: 4 }}>
                          {onEditRow && (
                            <button
                              type="button"
                              className="ghost icon-btn"
                              style={{ minBlockSize: 26, minInlineSize: 26 }}
                              aria-label={`Edit row ${rIdx + 1}`}
                              title="Edit row"
                              onClick={() => onEditRow(rowObj)}
                            >
                              <Edit3 size={13} aria-hidden="true" />
                            </button>
                          )}
                          {onDeleteRow && (
                            <button
                              type="button"
                              className="ghost icon-btn danger"
                              style={{ minBlockSize: 26, minInlineSize: 26 }}
                              aria-label={`Delete row ${rIdx + 1}`}
                              title="Delete row"
                              onClick={() => onDeleteRow(rowObj)}
                            >
                              <Trash2 size={13} aria-hidden="true" />
                            </button>
                          )}
                        </div>
                      </td>
                    )}
                    {result.columns.map((col, cIdx) => {
                      const cell = formatCell(row[cIdx]);
                      return (
                        <td
                          key={`${rIdx}-${cIdx}`}
                          data-label={col}
                          className={cell.className}
                          title={cell.text}
                        >
                          {cell.text}
                        </td>
                      );
                    })}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
