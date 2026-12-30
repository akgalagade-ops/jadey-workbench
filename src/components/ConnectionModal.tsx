import { useEffect, useId, useRef, useState } from "react";
import { CheckCircle2, Plug, Shield, X } from "lucide-react";
import { api } from "../api";
import {
  ENGINE_META,
  type ConnectionProfile,
  type DbEngine,
  type TlsMode,
} from "../types";

interface ConnectionModalProps {
  open: boolean;
  initialProfile: ConnectionProfile | null;
  onClose: () => void;
  onSaved: (profiles: ConnectionProfile[]) => void;
}

const ENGINES: DbEngine[] = ["postgres", "mysql", "redis", "mongodb"];

function makeEmptyProfile(engine: DbEngine = "postgres"): ConnectionProfile {
  const meta = ENGINE_META[engine];
  return {
    id: "",
    name: "",
    engine,
    host: "127.0.0.1",
    port: meta.defaultPort,
    username: engine === "postgres" ? "postgres" : engine === "mysql" ? "root" : "",
    password: "",
    database: meta.defaultDb,
    connectionUri: "",
    tlsMode: "disable",
    color: meta.color,
    createdAt: "",
    updatedAt: "",
  };
}

export function ConnectionModal({
  open,
  initialProfile,
  onClose,
  onSaved,
}: ConnectionModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const [form, setForm] = useState<ConnectionProfile>(() => makeEmptyProfile());
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testMsg, setTestMsg] = useState<{ ok: boolean; text: string } | null>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open) {
      setForm(initialProfile ? { ...initialProfile } : makeEmptyProfile());
      setTestMsg(null);
      if (!dialog.open) {
        dialog.showModal();
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open, initialProfile]);

  const handleEngineChange = (engine: DbEngine) => {
    const meta = ENGINE_META[engine];
    setForm((prev) => ({
      ...prev,
      engine,
      port: meta.defaultPort,
      database: meta.defaultDb,
      username: engine === "postgres" ? "postgres" : engine === "mysql" ? "root" : "",
      color: meta.color,
    }));
    setTestMsg(null);
  };

  const handleTest = async () => {
    setTesting(true);
    setTestMsg(null);
    try {
      const res = await api.testConnection(form);
      setTestMsg({
        ok: true,
        text: `Connected! ${res.serverVersion ?? ENGINE_META[res.engine].label}`,
      });
    } catch (err) {
      setTestMsg({ ok: false, text: String(err) });
    } finally {
      setTesting(false);
    }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    setTestMsg(null);
    try {
      const payload: ConnectionProfile = {
        ...form,
        name:
          form.name.trim() ||
          `${ENGINE_META[form.engine].label} (${form.host}:${form.port})`,
      };
      const updated = await api.saveProfile(payload);
      onSaved(updated);
      onClose();
    } catch (err) {
      setTestMsg({ ok: false, text: String(err) });
    } finally {
      setSaving(false);
    }
  };

  return (
    <dialog
      ref={dialogRef}
      className="app-dialog"
      aria-labelledby={titleId}
      onClose={onClose}
    >
      <div className="dialog-header">
        <h1 id={titleId}>
          {initialProfile ? "Edit Database Connection" : "New Database Connection"}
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

      <form onSubmit={handleSubmit} style={{ display: "contents" }}>
        <div className="dialog-body">
          <div className="form-field">
            <label>Database Engine</label>
            <div className="segmented" role="group" aria-label="Database engine">
              {ENGINES.map((eng) => (
                <button
                  key={eng}
                  type="button"
                  className={form.engine === eng ? "active" : ""}
                  onClick={() => handleEngineChange(eng)}
                >
                  {ENGINE_META[eng].label}
                </button>
              ))}
            </div>
          </div>

          <div className="form-grid">
            <div className="form-field full">
              <label htmlFor="conn-name">Profile Name</label>
              <input
                id="conn-name"
                autoFocus
                placeholder={`Production ${ENGINE_META[form.engine].label}`}
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
              />
            </div>

            <div className="form-field">
              <label htmlFor="conn-host">Host</label>
              <input
                id="conn-host"
                placeholder="127.0.0.1"
                value={form.host}
                onChange={(e) => setForm({ ...form, host: e.target.value })}
              />
            </div>

            <div className="form-field">
              <label htmlFor="conn-port">Port</label>
              <input
                id="conn-port"
                type="number"
                value={form.port}
                onChange={(e) =>
                  setForm({ ...form, port: Number(e.target.value) || 0 })
                }
              />
            </div>

            <div className="form-field">
              <label htmlFor="conn-user">Username</label>
              <input
                id="conn-user"
                placeholder={form.engine === "redis" ? "(optional)" : "username"}
                value={form.username ?? ""}
                onChange={(e) => setForm({ ...form, username: e.target.value })}
              />
            </div>

            <div className="form-field">
              <label htmlFor="conn-pass">Password</label>
              <input
                id="conn-pass"
                type="password"
                placeholder="••••••••"
                value={form.password ?? ""}
                onChange={(e) => setForm({ ...form, password: e.target.value })}
              />
            </div>

            <div className="form-field">
              <label htmlFor="conn-db">
                {form.engine === "redis" ? "DB Index (0-15)" : "Database"}
              </label>
              <input
                id="conn-db"
                placeholder={ENGINE_META[form.engine].defaultDb}
                value={form.database ?? ""}
                onChange={(e) => setForm({ ...form, database: e.target.value })}
              />
            </div>

            <div className="form-field">
              <label htmlFor="conn-tls">
                <Shield size={12} aria-hidden="true" style={{ verticalAlign: "-1px" }} />{" "}
                TLS / SSL
              </label>
              <select
                id="conn-tls"
                value={form.tlsMode}
                onChange={(e) =>
                  setForm({ ...form, tlsMode: e.target.value as TlsMode })
                }
              >
                <option value="disable">Disabled (Plain TCP)</option>
                <option value="require">TLS Required (Verify CA)</option>
                <option value="insecure_skip_verify">
                  TLS (Allow Self-Signed)
                </option>
              </select>
            </div>

            <div className="form-field full">
              <label htmlFor="conn-uri">
                Connection URI (optional — overrides host/port/auth)
              </label>
              <input
                id="conn-uri"
                placeholder={
                  form.engine === "mongodb"
                    ? "mongodb+srv://user:pass@cluster.mongodb.net/mydb"
                    : form.engine === "redis"
                      ? "rediss://:password@host:6379/0"
                      : `${form.engine}://user:pass@host:${form.port}/dbname`
                }
                value={form.connectionUri ?? ""}
                onChange={(e) =>
                  setForm({ ...form, connectionUri: e.target.value })
                }
              />
            </div>
          </div>

          {testMsg && (
            <div className={`banner ${testMsg.ok ? "success" : "error"}`} style={{ margin: 0 }}>
              {testMsg.ok && (
                <CheckCircle2
                  size={15}
                  aria-hidden="true"
                  style={{ verticalAlign: "-2px", marginRight: 6 }}
                />
              )}
              {testMsg.text}
            </div>
          )}
        </div>

        <div className="dialog-footer">
          <button type="button" onClick={handleTest} disabled={testing}>
            <Plug size={15} aria-hidden="true" />
            {testing ? "Testing..." : "Test Connection"}
          </button>
          <button type="button" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="primary" disabled={saving}>
            {saving ? "Saving..." : "Save Connection"}
          </button>
        </div>
      </form>
    </dialog>
  );
}
