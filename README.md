# dbmigrate

A database migration tool written in Rust. It scans a folder of migration sub-folders,
assembles SQL scripts from `.apply` and `.undo` files, and executes them against a database
by shelling out to a configurable CLI tool (e.g. `psql`, `mysql`, `sqlcmd`).

---

## Building

Requires Rust 1.70 or later. Install via [rustup](https://rustup.rs/).

```bash
cargo build --release
# Binary will be at ./target/release/dbmigrate
```

---

## Migration Folder Structure

```
migrations/
├── 001_initial_schema/
│   ├── 001_create_tables.apply
│   └── 001_create_tables.undo
├── 002_user_profiles/
│   ├── 001_add_profile_columns.apply
│   └── 001_add_profile_columns.undo
└── 003_add_indexes/
    ├── 001_create_indexes.apply
    └── 001_create_indexes.undo
```

- **Sub-folders** are processed in **case-insensitive lexical order**.
- Each sub-folder contains `.apply` files (run in apply mode) and `.undo` files (run in undo mode).
- Within a folder, files are sorted **case-insensitively** — lexically ascending for apply, **reversed** for undo.

---

## SQL File Comments

The leading block of `--` comment lines at the top of each file is parsed for directives:

| Directive | Behaviour |
|-----------|-----------|
| `-- WARNING <message>` | Logs the message as a warning; processing continues |
| `-- ERROR <message>`   | Logs the message as an error; **all processing stops immediately** |

Directives are **case-insensitive** (`warning`, `Warning`, `WARNING` all work).
Comments that appear after any non-comment SQL line are **ignored**.

Example:
```sql
-- WARNING This drops a column. Back up your data first.
-- This is a plain comment and is ignored.

ALTER TABLE users DROP COLUMN legacy_field;
```

---

## db_version Table

The tool expects (and will auto-create) a table in your database:

```sql
CREATE TABLE IF NOT EXISTS db_version (
    applied_name VARCHAR(255) NOT NULL,
    applied_at   TIMESTAMP    NOT NULL,
    CONSTRAINT db_version_applied_name_unique UNIQUE (applied_name)
);
```

- In **apply mode**, a row is inserted for each successfully applied folder.
- In **undo mode**, the corresponding row is deleted.
- The table creation and each migration's data change are both **transactional**.

---

## Transactions

Each migration folder's combined SQL script is automatically wrapped:

```sql
BEGIN;

-- === File: 001_create_tables.apply ===
<user sql>

-- === db_version update ===
INSERT INTO db_version ...

COMMIT;
```

If the CLI tool exits with a non-zero code, the transaction is left open for the database
to roll back on connection close, or you can add an explicit `ROLLBACK` in your SQL tool's
error handling. The `db_version` update is always part of the same transaction as the user SQL.

---

## Configuration

Configuration can be provided via a **TOML file** and/or **CLI arguments**.
**CLI arguments always take precedence** over the config file.

The config file is loaded from `./dbmigrate.toml` by default, or from the path
specified by `--config`.

### Config File (`dbmigrate.toml`)

```toml
# Path to the migrations root folder
folder = "./migrations"

# Path to the SQL CLI tool
tool = "/usr/bin/psql"

# Arguments for the CLI tool ({script} is replaced with the temp script path)
tool_args = [
    "--host=localhost",
    "--port=5432",
    "--username=myuser",
    "--dbname=mydb",
    "--file={script}",
]

# Environment variables to set when invoking the CLI tool (NAME=VALUE format)
env_vars = [
    "PGPASSWORD=secret",
]
```

See `dbmigrate.toml.example` for examples for PostgreSQL, MySQL, and SQL Server.

### `{script}` Placeholder

One of the `tool_args` entries may contain `{script}`, which will be replaced at
runtime with the path to the generated temporary SQL file.

If **no** argument contains `{script}`, the script path is **appended as the last argument**.

### Environment Variables

The `--env` option (or `env_vars` in the config file) sets environment variables in the
child process when the SQL CLI tool is invoked. This is the recommended way to pass
credentials rather than embedding them in `tool_args`, as it avoids them appearing in
process listings.

A common use case is bypassing `psql`'s interactive password prompt by setting
`PGPASSWORD`. When `PGPASSWORD` is set in the environment, `psql` reads the password
from it automatically without prompting:

```bash
dbmigrate --env PGPASSWORD=secret apply
```

Or in `dbmigrate.toml`:

```toml
env_vars = ["PGPASSWORD=secret"]
```

> **Security note:** Storing passwords in a config file carries risk if the file is
> world-readable or committed to source control. Consider using a secrets manager or
> setting `PGPASSWORD` in the shell environment before invoking `dbmigrate` instead.

When the same variable name appears in both the config file and a `--env` argument,
the CLI argument takes precedence.

---

## Usage

```
dbmigrate [OPTIONS] <COMMAND>

Commands:
  apply   Apply pending migrations
  undo    Undo previously applied migrations

Options:
  -f, --folder <FOLDER>           Path to the migrations root folder
  -c, --config <CONFIG>           Path to TOML config file [default: ./dbmigrate.toml]
  -t, --tool <TOOL>               Path to the SQL CLI tool
  -a, --tool-arg <ARG>            Additional argument for the CLI tool (repeatable)
  -e, --env <NAME=VALUE>          Set an environment variable for the CLI tool (repeatable)
      --concat-op <OP>            SQL concatenation operator [default: ||]
  -n, --dry-run                   Show what would happen without executing anything
      --dry-run-output <FOLDER>   Write generated SQL scripts to this folder (dry-run only)
  -h, --help                      Print help
  -V, --version                   Print version
```

### Apply Mode

```bash
# Apply all pending migrations using config file
dbmigrate apply

# Apply with explicit settings (overrides config file)
dbmigrate --folder ./migrations --tool /usr/bin/psql \
  --tool-arg "--dbname=mydb" --tool-arg "--file={script}" apply

# Dry run — show what would be applied
dbmigrate --dry-run apply

# Dry run — also write generated SQL scripts to a folder
dbmigrate --dry-run --dry-run-output ./dry-run-scripts apply
```

### Undo Mode

```bash
# Undo the most recently applied migration (default)
dbmigrate undo

# Undo all applied migrations (in reverse order)
dbmigrate undo --all

# Undo back to (but not including) a named migration
# After this, 001_initial_schema is the current state
dbmigrate undo --target 001_initial_schema

# Dry run undo
dbmigrate --dry-run undo --all
```

---

## Undo Scope Reference

| Flag | Behaviour |
|------|-----------|
| *(none)* | Undo the single most recently applied migration |
| `--all` | Undo all applied migrations, newest first |
| `--target <name>` | Undo down to but **not including** the named folder |

The `--target` name must exist in the `db_version` table or the tool will error before making any changes.

---

## Dry Run Mode

When `--dry-run` is specified:

- No SQL is executed against the database.
- The tool logs a summary of which folders and files would be processed.
- The `db_version` table is not queried (all folders are treated as candidates).
- If `--dry-run-output <folder>` is also given, the generated SQL scripts are written to that folder.
  - The folder must already exist.
  - Existing files that would be overwritten cause a **warning** (but are still overwritten).

---

## Exit Codes

| Code | Meaning |
|------|---------|
| `0`  | Success |
| `1`  | Error (configuration, SQL execution failure, ERROR directive, etc.) |
