# Ruckus

**Ruckus** is a modular Rust coding agent platform featuring a core agentic harness, hash-anchored local editing tools, web fetch & search, ACP (Agent Client Protocol) over stdio and WebSockets, A2A (Agent2Agent v1.0) inter-agent coordination, a self-hosted Rust WebSocket remote-control server backed by PostgreSQL ([PGOP](https://pgop.ruck.io)), and a SvelteKit 3 web interface built with `@ruckc/truss-ui`.

## Workspace Layout

- `crates/ruckus-core` — Core agentic harness: OpenAI-compatible streaming SSE provider (`LlmProvider`), `Tool`/`ToolRegistry`, interactive permission hooks, session management, and hierarchical `SubagentManager` + `AgentBus`.
- `crates/ruckus-tools-local` — Workspace-scoped local tools: `read_file` (with 4-char line content hashes), atomic `hashedit`, `write_file`, `list_dir`, `glob`, `grep`, and `shell`.
- `crates/ruckus-tools-web` — `web_fetch` (HTML-to-Markdown with private-IP SSRF guards) and pluggable `web_search` (`BraveSearchProvider`, `TavilySearchProvider`, `SearxngSearchProvider`, `FallbackSearchProvider`).
- `crates/ruckus-a2a` — A2A v1.0 wire types, Agent Card discovery (`/.well-known/agent-card.json`), JSON-RPC 2.0 + SSE client & Axum router, and `RemoteAgentDispatcher` integration for subagent delegation.
- `crates/ruckus-acp` — ACP JSON-RPC 2.0 adapter (`initialize`, `session/new`, `session/load`, `session/prompt`, `session/cancel`, `session/request_permission`), stdio transport (`ruckus acp`), and outbound WebSocket uplink client (`ruckus connect`).
- `crates/ruckus-server` — Self-hosted Rust + Axum + WebSockets remote-control hub and A2A gateway backed by PostgreSQL (`sqlx` migrations), with OIDC Authorization Code + PKCE session cookies, built-in RFC 8628 CLI Device Flow, Personal Access Tokens, and OIDC Bearer JWT verification.
- `crates/ruckus-cli` — `ruckus` binary (`chat`, `run`, `acp`, `login`, `connect`).
- `web/` — SvelteKit 3 (`@sveltejs/adapter-node`, Vite 8, Svelte 5) UI using `@ruckc/truss-ui`, `@ruckc/truss-chat`, `@ruckc/truss-markdown`, and `@ruckc/truss-graph`.
- `charts/ruckus/` — Helm chart deploying `ruckus-server`, `ruckus-web`, PGOP (`pgop.ruck.io/v1alpha1`) PostgreSQL `Cluster`/`Role`/`Database`, and Enzarb (`enzarb.dev/v1alpha1`) `Exposure` + `OidcClient` resources (defaulting to `ruckus.enzarb.com`).
- `deploy/pgop/` — Standalone PostgreSQL Operator (`pgop.ruck.io/v1alpha1`) `Cluster`, `Role`, `Database`, and `ruckus-server` Kubernetes manifests.

## Quick Start

### Build & Test (`mise` tasks)

```bash
# List available mise tasks
mise tasks

# Run all Rust tests and Web UI typechecks
mise run test

# Build the Rust workspace and SvelteKit 3 Web UI
mise run build

# Individual targets
mise run rust:test
mise run rust:build
mise run web:check
mise run web:build
mise run dev:db
mise run dev:server
mise run dev:web
```

### Local CLI, TOML Configuration & ACP

Ruckus layers `~/.config/ruckus/config.toml` (global) with optional `./ruckus.toml` (project settings), or loads an explicit file via `--config <path>`. TOML string values support environment variable interpolation:

- `${VAR}` — required (errors with the exact config key path if unset or empty)
- `${VAR:-default}` — fallback value when unset or empty
- `${VAR?}` — optional (becomes unset/`None` when undefined)
- `$$` — literal `$`

```bash
# Generate a documented starter config in ~/.config/ruckus/config.toml (or ./ruckus.toml with --project)
cargo run -p ruckus-cli -- config init
cargo run -p ruckus-cli -- config set llms.default.api_key '${OPENAI_API_KEY}'
cargo run -p ruckus-cli -- config show
cargo run -p ruckus-cli -- config validate

# Interactive chat (or switch named profiles from [llms.<name>])
cargo run -p ruckus-cli -- chat
cargo run -p ruckus-cli -- --profile qwen3 chat
cargo run -p ruckus-cli -- --profile qwen3_coder chat

# Single-shot prompt
cargo run -p ruckus-cli -- run "Inspect Cargo.toml and summarize the workspace"

# Run as an ACP stdio agent (for Zed / IDE integration)
cargo run -p ruckus-cli -- acp
```

#### What a repository's `ruckus.toml` can change

It arrives with whatever repository you check out, so ruckus applies only harmless settings from it: the agent's name, role, system prompt and turn limit, which of *your* LLM profiles to use, shell timeout and read limits, and switching tools off. Endpoints, keys, servers, A2A peers, approvals and `${VAR}` expansion are ignored there, with a warning. Pass `--trust-project` to apply the whole file.

### Headless runs & model access

```bash
# Never asks anything; exits non-zero on failure. Text after `--` is never read as a flag.
ruckus run --headless --auto-approve -- "$PROMPT"
echo "$PROMPT" | ruckus run --headless --auto-approve -

ruckus auth login            # save an endpoint, model and API key (asked without echo)
ruckus auth status --json    # exit 0 if the model is usable, 1 if not; makes no network call
ruckus auth status --check   # also asks the model for a short answer
```

`ruckus auth` is about the model. `ruckus login` signs in to a `ruckus-server` for remote control.

- `RUCKUS_CONFIG_DIR` — directory for `config.toml` and `credentials.json` (default `~/.config/ruckus`). `/etc/ruckus/config.toml` holds machine-wide defaults below it.
- `RUCKUS_OSC7501=on` — report activity to the terminal (`ESC ] 7501 ; working|waiting|done|failed BEL`) from `chat` and `run`.
- `EZ_MYLLM_BASE_URL`, `MYLLM_API_KEY` — when the first is set, as in enzarb sandboxes, a built-in `myllm` profile is the default until another model is configured. It uses `chat`, the gateway's name for its current chat model, and waits up to 5 minutes when that model is being restarted.

Ruckus doesn't update itself and sends no telemetry.

### Releases

Releases are automatic. When a push to `main` changes something that ships (`crates/`, `web/`, `charts/`, `deploy/docker/` or the Cargo files, not Markdown), CI picks the next version, builds and publishes everything, then creates the `vX.Y.Z` tag and GitHub release. The commit messages since the last release decide the version:

| Commit message | Before 1.0 | From 1.0 |
| --- | --- | --- |
| `feat!: …`, or a `BREAKING CHANGE: …` line | minor | major |
| `feat: …` | minor | minor |
| anything else | patch | patch |

To force a release, for example to reach 1.0, run the CI workflow by hand on `main` and choose the bump. Don't edit versions: the files on `main` stay at `0.0.0-dev`, and CI stamps the real version into each build.

Each release has a static linux-x64 binary (`ruckus-x86_64-unknown-linux-musl.tar.gz`, with its SHA-256), `server` and `web` images, and the Helm chart, all under the same version. It doesn't deploy anything: `deploy/helmchart.yaml` pins the chart version that runs.

### Remote Control Server + Web UI

#### Option A: Kubernetes via Helm (`charts/ruckus` & `HelmChart` CR)

Deploys `ruckus-server`, `ruckus-web`, a [PGOP](https://pgop.ruck.io) PostgreSQL `Cluster`/`Role`/`Database`, an `enzarb.dev/v1alpha1` `OidcClient`, and an `enzarb.dev/v1alpha1` `Exposure` (replacing `rprox` with path-based routing for `/ws`, `/api`, `/auth`, `/a2a`, and `/healthz` to `ruckus-server` and `/` to `ruckus-web`):

```bash
# Deploy via Enzarb HelmChart CR (enzarb.dev/v1alpha1, OCI chart on enzarb.io)
kubectl apply -f deploy/helmchart.yaml

# Or install directly with Helm
helm upgrade --install ruckus ./charts/ruckus \
  --namespace env-ruckus \
  --create-namespace
```

By default the chart serves `https://ruckus.enzarb.com`, pulls `enzarb.io/enzarb/ruckus/{server,web}:latest` using the `enzarb-registry` `imagePullSecret`, creates `OidcClient/ruckus` (wiring `enzarb-oidc-ruckus` including internal OIDC discovery/JWKS/token URLs into `ruckus-server`), and provisions PGOP `Cluster`/`Role`/`Database` (wiring `ruckus-ruckus-app-credentials` into `DATABASE_URL`). GitHub Actions CI (`.github/workflows/ci.yml`) runs on the `enzarb` runner to test the workspace, lint the chart, push both container images to `enzarb.io/enzarb/ruckus/{server,web}`, and push the OCI Helm chart to `oci://enzarb.io/enzarb/ruckus/charts/ruckus`.

#### Option B: Full Stack via Docker Compose (Postgres + Server + Web UI + Proxy)

```bash
cp .env.example .env
# Edit .env with your OIDC settings (or ALLOW_INSECURE_DEV_AUTH=true for local dev)
docker compose up --build
# or: mise run dev:up
```

Open `http://localhost:8080` ([`rprox`](https://github.com/ruckc/rprox) reverse-proxies `/api/*`, `/auth/*`, `/a2a/*`, `/ws/*`, and `/healthz` to `ruckus-server`, and serves the SvelteKit 3 `@sveltejs/adapter-node` UI on the same origin).

#### Option C: Local Dev Processes

1. **Start PostgreSQL** (via Docker Compose, or deploy `deploy/pgop/postgres.yaml` on Kubernetes with PGOP):

   ```bash
   docker compose up -d db
   # or: mise run dev:db
   ```

2. **Start `ruckus-server`**:

   ```bash
   export DATABASE_URL="postgres://ruckus:ruckus-dev-password@127.0.0.1:5432/ruckus"
   export PUBLIC_BASE_URL="http://localhost:5173"
   export OIDC_ISSUER_URL="https://idp.example.com"
   export OIDC_CLIENT_ID="ruckus"
   export OIDC_CLIENT_SECRET="..."
   cargo run -p ruckus-server
   ```

   *(For local testing without an OIDC provider, you can explicitly set `ALLOW_INSECURE_DEV_AUTH=true`.)*

3. **Start the SvelteKit 3 Web UI**:

   ```bash
   cd web
   npm install
   npm run dev
   ```

4. **Authenticate & Connect a Local Agent via Device Flow**:

   ```bash
   cargo run -p ruckus-cli -- login --server http://localhost:5173
   cargo run -p ruckus-cli -- connect --server http://localhost:5173
   ```
