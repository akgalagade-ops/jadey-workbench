# Jadey Workbench

Native cross-platform database workbench for **PostgreSQL**, **MySQL**, **Redis**, and **MongoDB** — built with **Tauri v2**, **Rust**, and **React + TypeScript** for **iOS**, **Windows**, and **macOS**.

---

## Supported Databases

| Database | Driver | TLS |
| --- | --- | --- |
| **PostgreSQL** | `tokio-postgres` | `rustls` (`tokio-postgres-rustls`) |
| **MySQL** | `mysql_async` | `rustls` |
| **Redis** | `redis` (async multiplexed) | `rustls` |
| **MongoDB** | `mongodb` | `rustls` |

All four drivers are pure-Rust async clients using `rustls` TLS — no system OpenSSL, `libpq`, or `libmysqlclient` dependencies are required on iOS, Windows, or macOS.

## Core Features

- **Connection Manager**: Encrypted local profile vault (AES-256-GCM), configurable TLS/SSL modes (`Disable`, `Require`, `Allow Self-Signed`), raw connection URI support, and live connection testing.
- **Schema & Keyspace Browser**: Inspect PostgreSQL schemas/tables/views/columns, MySQL databases/tables/columns, MongoDB databases/collections, and Redis keys (with types and TTLs) with one-click quick queries.
- **Query Workbench**:
  - Multi-statement SQL execution for PostgreSQL & MySQL (`Ctrl/Cmd + Enter`).
  - Multi-line Redis command execution with quoted argument parsing.
  - MongoDB JSON command execution (`find`, `count`, `aggregate`, `insertOne`, `insertMany`, `updateMany`, `deleteMany`, `runCommand`) plus shell shorthand (`db.users.find({})`).
  - Sortable responsive results table, JSON document viewer, quick CSV/JSON result export, query history, and saved queries.
- **Database Export & Import**:
  - **SQL Dump (`.sql`)** for PostgreSQL and MySQL (including optional `CREATE TABLE` DDL).
  - **JSON (`.json`) & NDJSON (`.ndjson`)** for all four engines (preserving Redis data types & TTLs and supporting multi-table/multi-collection backups).
  - **CSV (`.csv`)** for tabular exports and imports with optional auto-table creation.
  - Native file dialogs on Windows/macOS and Files app / WebView download & upload on iOS.

## Project Structure

```text
jadey-workbench/
├── src/                  # React + TypeScript frontend (Vite)
│   ├── components/       # UI components
│   ├── api.ts            # Tauri IPC bridge
│   └── types.ts          # Shared frontend types
├── src-tauri/            # Rust backend & Tauri v2 configuration
│   ├── src/
│   │   ├── db/           # PostgreSQL, MySQL, Redis, and MongoDB drivers
│   │   ├── storage.rs    # Encrypted local connection & query vault
│   │   ├── tls.rs        # Pure-Rust rustls configuration
│   │   └── lib.rs        # Tauri command handlers
│   └── tauri.conf.json   # App metadata and bundle settings
└── .github/workflows/    # CI/CD build workflows
```

## Getting Started

### Prerequisites

- **Node.js** 22+
- **Rust & Cargo** (stable toolchain)
- **Windows**: Windows 10/11 with MSVC Build Tools and WebView2 Runtime
- **macOS / iOS**: macOS with Xcode and iOS Rust targets (`rustup target add aarch64-apple-ios aarch64-apple-ios-sim`)

### Clone & Install

```bash
git clone https://github.com/akgalagade-ops/jadey-workbench.git
cd jadey-workbench
npm install
```

### Run Desktop Dev Mode (Windows / macOS)

```bash
npm run tauri:dev
```

### Build Desktop Installers (Windows `.msi` / `.exe`, macOS `.dmg`)

Run locally on the target OS, or trigger the included GitHub Actions workflow (`.github/workflows/build.yml`):

```bash
npm run tauri:build
```

### Run & Build for iOS (macOS with Xcode)

```bash
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
npm run tauri:ios:init
npm run tauri:ios:dev

# Production archive
npm run tauri:ios:build
```

## Security

- Connection profiles are stored locally in an **AES-256-GCM** encrypted vault.
- All database connections use pure-Rust **rustls** TLS when enabled.
- If you discover a security vulnerability, please report it privately via GitHub Security Advisories rather than opening a public issue.

## Contributing

Contributions are welcome! To get started:

1. Fork the repository and create a feature branch (`git checkout -b feat/your-feature`).
2. Make your changes and verify both the frontend (`npm run build`) and Rust backend (`cargo check` in `src-tauri/`).
3. Open a Pull Request describing your changes clearly.

Feel free to open an issue for bug reports, database driver requests, or UI/UX suggestions.

## License

This project is open source. See the [LICENSE](./LICENSE) file for details.
