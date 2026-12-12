# Optional telemetry implementation plan

Status: consent persistence, the typed report schema, bounded collector, GUI/TUI/CLI controls, activation instrumentation, and hosting are implemented. The receiver runs as a Cloudflare Worker at `https://telemetry.rajveer.tech/v1/telemetry`, and all new GUI/TUI/CLI builds share that recipient. Releases published before 2026-11-10 used `https://nixb.duckdns.org:58443/v1/telemetry` on a VM, which is retired; their reports are no longer received. Fresh installs count app starts by default. Rebuild outcomes are opt-in and a master switch disables both categories. Automated tests inject controlled receivers; production verification uses synthetic reports sent explicitly by the maintainer.

The shared telemetry module covers release adoption, interface usage, supported platforms, and aggregate activation outcomes. Delivery requires the master switch, an enabled category, the current disclosure version, and a configured recipient. These measurements should help choose supported builds and spot changes in reported rebuild reliability.

## Collection contract

- Fresh installs and existing settings files without telemetry fields default to disabled. Upgrading never enables collection.
- While disabled, create no telemetry worker, HTTP client, counters, queue, identifier, or telemetry files. Perform no telemetry DNS lookup or request. Ordinary Nix and GitHub functionality keeps its existing network behavior.
- Collect only actions occurring during a valid consent period. Enabling collection never imports search history, manifests, recovery state, or earlier activity.
- Disabling stops collection in the current process, discards pending reports, and cancels its active request. Other instances recheck saved consent before aggregating or sending. A request already transmitted cannot be recalled.
- Telemetry failures never change command results, rebuild outcomes, terminal output, or UI responsiveness. Delivery is optional and may lose reports.
- Show the data categories and destination before enabling. Provide an offline payload example. Use a normal settings row, with no startup prompt, banner, recurring reminder, or reward for enabling it.

Use the wording "basic usage data" rather than promising anonymity. A receiving server necessarily sees the connection's source IP, even when the payload contains no identifier. The design follows the data minimization and consent principles in the [W3C Privacy Principles](https://www.w3.org/TR/privacy-principles/).

## Allowed data

Use two typed observations. Aggregate their counts in memory before delivery and store only aggregate counters at the receiver.

| Observation | Allowed fields | Counting rule |
| --- | --- | --- |
| `app_started` | Schema version, app release, interface, OS family, CPU architecture | Once after successful GUI/TUI initialization, or dispatch of an eligible CLI command. |
| `activation_finished` | The same common fields, target, activation kind, outcome, duration bucket | Once per completed activation attempt, including a retry as a separate attempt. |

Constrain every dimension. Interface is `gui`, `tui`, or `cli`, regardless of CLI alias. OS and architecture use small allowlists with `other`. Release is the Cargo major/minor/patch version without custom build metadata. Target is `home-manager` or `nixos`. Activation kind is `configuration` or `packages`; a system update is reported as `configuration`. Outcome is `succeeded`, `failed`, or `cancelled`. Duration uses monotonic elapsed time, bucketed into under 10 seconds, 10 to 59 seconds, 1 to 4 minutes, 5 to 14 minutes, and 15 minutes or longer.

Do not collect search queries, package names, installed package lists, flake URLs or revisions, option paths or values, file paths, usernames, hostnames, machine identifiers, credentials, command arguments, environment contents, raw errors, build logs, panic reports, hardware inventories, or precise client timestamps. Do not hash these values and send the hashes. Do not create installation IDs, session IDs, cookies, or device fingerprints. UI clicks and page visits are outside this first version.

An activation attempt covers the whole profile update or configuration rebuild. Internal subprocesses and profile follow-up steps do not each count as attempts. A failed attempt means the runner reported failure; it does not prove that files or the active system stayed unchanged. Dry runs, declined confirmations, writes with `--no-rebuild`, and profile generation/rollback commands do not produce activation observations. Missing terminal events and process crashes remain unreported.

Without persistent identifiers, launch counts cannot measure unique installations, active users, or retention. Optional participation and delivery losses also bias the results. Report outcomes as counts of observed completed attempts, with explicit denominators. Do not present them as overall user success rates.

## Consent and settings

The serde-defaulted `TelemetrySettings` value in `nixbox-config::Config` stores collection preferences. These are the defaults when no settings file exists:

```json
{
	"telemetry": {
		"enabled": true,
		"app_starts": true,
		"activation_outcomes": false,
		"consent_version": 4,
		"revision": 0
	}
}
```

`consent_version` records the disclosed collection contract. Version 4 discloses the Cloudflare recipient `https://telemetry.rajveer.tech/v1/telemetry`. Consent from versions 1 to 3 is insufficient; version 3 disclosed the retired DuckDNS recipient. Enabling through a supported control sets the current version. New categories or a new recipient require fresh consent; ordinary releases using the same contract retain the existing choice. `revision` is a local counter changed by explicit consent updates. It never leaves the machine. Pending observations from a different revision must be discarded, including after a rapid disable/enable cycle.

Existing settings with telemetry off or absent stay off. Older opt-ins keep app-start counts and can opt in to rebuild outcomes individually. Effective collection requires master enablement, an enabled category, the current disclosure version, and no disabling override. Support `NIXBOX_NO_TELEMETRY=1` and `DO_NOT_TRACK=1`. Environment variables may disable collection but may never enable it. Suppress production delivery in debug builds, automated tests, CI, and the existing `NIXBOX_VM_BUILD` workflow. Tests use an explicitly injected local receiver.

`Config::save` now serializes settings updates with a shared lock, writes a synchronized temporary file, and replaces the destination atomically. Ordinary saves preserve the latest telemetry choice from disk. `Config::set_telemetry_enabled` persists explicit consent changes while preserving other saved settings, ready for GUI, TUI, and CLI controls. This prevents an older open instance from restoring consent when it saves a theme or recent search. Unreadable, malformed, or unsupported settings fail closed. Invalid settings retain their existing startup error. Persistence lives in `crates/nixbox-config/src/settings.rs`.

Explicit preference changes must persist successfully before a worker starts with the new settings. Disabling first stops the local worker, then persists the choice. If saving fails, keep the current process disabled and show the failure; do not claim the choice was saved or that other instances have stopped. Recheck consent and its revision immediately before transmission. Never rely solely on the settings snapshot taken at startup.

## Shared module and instrumentation

`crates/nixbox-core/src/telemetry.rs` owns observation types, consent checks, aggregation, transport, cancellation, and delivery limits. `telemetry/schema.rs` defines the client/receiver contract. The config crate holds persisted settings and their safe mutation. There are still seven published crates and the existing publish order.

Keep the caller interface small: construct an inert handle with an explicit interface identity, record a typed observation, and refresh consent after a user change. Construction itself must not start collection. Attach the handle to `Session` for the interactive applications and pass it through CLI dispatch to activation execution. `Engine::load`, `Engine::with_config`, and library use must not start telemetry implicitly. Avoid a process-global singleton.

| Location | Planned change |
| --- | --- |
| Workspace and core Cargo manifests, `Cargo.lock` | Add a direct HTTP dependency with only the needed TLS/JSON capabilities. Review the effect on CLI/TUI package size and Nix builds. |
| `crates/nixbox/src/native.rs` | Own the GUI handle and worker lifetime. Count a start after the window opens successfully. The askpass branch exits before telemetry setup. |
| `crates/nixbox-tui/src/main.rs`, `app.rs` | Own the TUI lifetime and count a start after terminal initialization succeeds. |
| `crates/nixbox-cmd/src/lib.rs`, `cli.rs` | Own the CLI lifetime and pass the handle explicitly through command execution. Help, version, completions, config controls, and telemetry inspection produce no reports. |
| `crates/nixbox-core/src/session.rs` | Record one outcome when an active attempt receives its terminal `BuildEvent`. Preserve start time, target, and activation kind in `ActiveBuild`; ignore duplicate terminal events. |
| `crates/nixbox-cmd/src/apply.rs` | Apply the same outcome mapping in `run_activation`, including resumed work. CLI activation bypasses `Session`, so it needs this separate hook. |
| `crates/nixbox/src/launcher.rs`, `askpass.rs` | Keep these paths free of telemetry. Only the launched native application counts a GUI start. |

Do not inspect `Op`, error strings, display labels, `BuildEvent::Line`, structured Nix logs, or generated files to infer telemetry fields. Map typed success/failure/cancellation states directly. Clear timing state on disable and exclude any attempt spanning a consent change, so opting in midway through a rebuild does not collect earlier activity.

## User controls

GUI Settings > Privacy and TUI Settings > Usage data offer a master switch and separate options for app starts and rebuild outcomes. Turning the master switch off preserves the saved choices for both categories. Both screens show the disclosure, effective status, recipient, and an offline synthetic example. Ctrl-S opens this page directly while a TUI repository operation is busy.

Extend the existing CLI configuration interface:

```bash
nb config set telemetry-enabled true
nb config set telemetry-enabled false
nb config get telemetry-enabled
nb config set telemetry-app-starts false
nb config set telemetry-activation-outcomes true
```

`set` accepts only `true` or `false` and calls the shared consent mutation function. An explicit enable command records consent without another prompt. `get` and `config show` expose the saved choice. Add `nb telemetry status` to show the effective choice and disabling reason, with `--json` support. Add `nb telemetry preview` to print a synthetic report through the real serializer, even while disabled. Neither command collects data or contacts the receiver. Include the same explanation and example in GUI/TUI settings so those users do not need the separate CLI installed.

## Delivery and receiver

Use a small endpoint controlled by the project. The selected hostname is `telemetry.rajveer.tech`, a Workers custom domain on the `rajveer.tech` Cloudflare zone. Cloudflare issues its certificate and manages its addresses. Keep the production recipient fixed and disclosed; do not add an environment variable that redirects reports to arbitrary production destinations.

The recipient constant is `nixbox_core::telemetry::RECIPIENT`, set to `Some("https://telemetry.rajveer.tech/v1/telemetry")`. GUI, TUI, CLI, Cargo installs, and Nix packages use the same shared core code. Existing published binaries need an upgrade containing this change; server configuration cannot modify an installed binary's recipient or consent. The hostname is resolved normally at delivery time, so moving the receiver only requires reattaching that hostname. Changing the recipient itself requires a source change, a consent version bump, and a new application release. Editing settings cannot bypass production disabling overrides.

The current wire format is NixBox's custom JSON schema, not OpenTelemetry or OTLP. The Axum endpoint accepts that schema only. An OpenTelemetry Collector cannot ingest these reports directly.

Use a direct HTTP dependency with JSON and Rustls, without an analytics SDK or automatic tracing export. Inject a receiver adapter and clock at internal test seams. Explicitly configure HTTPS-only delivery, no redirects, no cookies, a fixed application user agent, a one-second connection timeout, and a two-second overall deadline. Do not spawn `curl` or reuse authenticated GitHub clients. Reqwest supports these controls, and its documented defaults require explicit [redirect](https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html#method.redirect) and [timeout](https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html#method.timeout) configuration.

Record through a bounded channel with `try_send`, which [returns without waiting for capacity](https://docs.rs/tokio/latest/tokio/sync/mpsc/struct.Sender.html#method.try_send). Use at most 64 queued observations and 32 aggregate counter groups. Saturate each count at 1,000 and bound a report to 8 KiB. Drop excess observations. Persist no pending reports or event history. The local consent revision belongs only to internal queue state and must never enter the payload.

For GUI/TUI, schedule the first report after startup without blocking it, then flush at most once per minute. A shutdown flush must respect the same cadence. For CLI, send one aggregate report at command completion. On exit, permit at most 100 ms of total asynchronous delivery time, including any request already running, then cancel remaining work. Reuse an existing in-flight send instead of submitting duplicate counters. Discard reports after any failed delivery, timeout, rate-limit response, or cancellation. Use no retries or offline replay. Short CLI commands and shutdown may lose reports; that is an accepted limit of this design.

The receiver must reject unknown fields, invalid enums, unsupported schema versions, out-of-range counts, and bodies over 8 KiB. Aggregate accepted counts directly into daily totals by the allowed dimensions, then discard request bodies. Keep aggregate totals for 90 days initially. Retain no raw reports or IP addresses in application, reverse-proxy, CDN, error, or request-body logs. Any source-IP abuse limits must use transient memory with a maximum ten-minute expiry. Do not enrich IPs with geolocation or send them to another analytics provider. Do not embed a purported secret ingestion key in the public client.

Before connecting release builds, verify the real hosting provider's logging and retention behavior. Document any unavoidable infrastructure retention before presenting the enable control. If the intended retention cannot be met, resolve the hosting choice first. Accepted aggregate counts cannot be attributed to a device for individual deletion; explain this along with the retention period. A server outage or rate limit silently drops the report on the client.

## Running the Axum receiver

The receiver is an optional example in `nixbox-core`, with Axum and bundled SQLite behind the `telemetry-receiver` feature. Normal GUI/TUI/CLI builds do not include those server dependencies. It writes only daily aggregate counters, without raw reports, IP addresses, client timestamps, or request logs.

```bash
devenv shell -- cargo run -p nixbox-core --features telemetry-receiver --example telemetry-receiver
```

By default it binds `127.0.0.1:8787` and creates a private `nixbox-telemetry.sqlite3` database in the working directory. Set `NIXBOX_TELEMETRY_BIND` and `NIXBOX_TELEMETRY_DATABASE` in the receiver process to change these. Its parent database directory must already exist. Production builds use `cargo build -p nixbox-core --features telemetry-receiver --example telemetry-receiver --release`; the executable is `target/release/examples/telemetry-receiver`.

`POST /v1/telemetry` accepts the schema shown by `nb telemetry preview`; `GET /health` returns 204. Accepted reports return 204, malformed or unsupported reports 400, bodies exceeding 8 KiB 413, and the global rate limit 429. Capacity or storage failures return 503. Errors never echo report content. The receiver permits 600 requests per minute, 32 concurrent HTTP requests, eight queued/running database writes, and at most 4,096 aggregate groups per UTC day. HTTP handling has a five-second deadline. These limits use no client addresses or persistent rate-limit records.

`daily_counts` groups by UTC day, release, interface, OS, architecture, and the typed observation. Repeated reports increment `total`; an individual total saturates at one trillion. The receiver retains the current UTC day plus the preceding 89 days. Cleanup runs on startup, ingestion, and every minute while idle, so expiry may lag the UTC day boundary by up to one minute. SQLite uses secure deletion and a delete journal. No public dashboard or query endpoint exposes the database; maintainers query it locally.

For production, run the receiver behind an HTTPS proxy with access logs and body capture disabled, and apply the same retention to backups and infrastructure logs. The receiver does not provide TLS termination or authenticate public ingestion with a client secret.

## Cloudflare Worker receiver

[`telemetry`](../telemetry) replaces the VM stack with a Cloudflare Worker and one SQLite-backed Durable Object, `TelemetryStore`. It needs no container, VPS, Nginx, or certificate renewal. `src/schema.ts` mirrors `telemetry/schema.rs` and must change with it. `src/index.ts` mirrors the Axum receiver: the same `daily_counts` table and observation keys, 8 KiB bodies, 4,096 groups per UTC day, totals saturating at one trillion, 90-day retention, 600 ingestion requests per minute held only in memory, and the same 204, 400, 403, 404, 413, 429, and 503 responses. Plain HTTP redirects to HTTPS with 308. A Durable Object alarm prunes expired days shortly after each UTC midnight, and every ingestion also prunes.

The Worker and its SQLite-backed Durable Object are supported on [Workers Free](https://developers.cloudflare.com/durable-objects/platform/pricing/). Check the Cloudflare account's Workers subscription before deploying. The account plan applies to every Worker in the account.

Workers observability and Logpush are disabled in `wrangler.jsonc`, and the code never logs or reads `CF-Connecting-IP`. Data lives only in the Durable Object, so there is no separate database volume or backup to expire.

```bash
cd telemetry
bun install --frozen-lockfile
bun test
bun run typecheck
node node_modules/wrangler/bin/wrangler.js dev --local-protocol https   # wrangler dev cannot forward requests under Bun
node node_modules/wrangler/bin/wrangler.js deploy                       # needs CLOUDFLARE_API_TOKEN and CLOUDFLARE_ACCOUNT_ID
```

The Worker is deployed only at the custom domain `telemetry.rajveer.tech`; `workers.dev` and preview URLs are disabled so no other public address receives reports. Cloudflare does not proxy port 58443, and DuckDNS cannot publish the CNAME a Workers custom domain needs, which is why the recipient moved from `nixb.duckdns.org:58443` and consent advanced to version 4.

On 2026-11-10, the custom domain returned 204 for health, 400 for malformed JSON, 413 for an 8,193-byte body, 403 for GET on the ingestion path, 404 for an unknown path, and 308 from HTTP to HTTPS, with a Google Trust Services certificate. Ingestion and aggregation were verified against `wrangler dev`; no synthetic counts were sent to production.

To query the counts, use the Durable Object's data studio in the Cloudflare dashboard, or add a temporary authenticated route; there is no public query endpoint.

### Hybrid TLS key exchange

Cloudflare's edge terminates client TLS for `telemetry.rajveer.tech`. The Worker handles the request after termination and uses a managed Durable Object binding for storage. The Wrangler configuration controls the hostname and binding, while the Cloudflare zone controls visitor-facing TLS. For a deployment pilot, attach a disposable Worker and its own Durable Object to a staging custom domain with an active edge certificate and TLS 1.3 enabled. Cloudflare automatically negotiates `X25519MLKEM768` with compatible clients. Verify both groups against the staging hostname before relying on this behavior for telemetry. [Cloudflare's Workers and visitor TLS guidance](https://developers.cloudflare.com/use-cases/solutions/protect-traffic-post-quantum-encryption/#workers-pages-and-storage)

The retired Docker and Nginx deployment used the DuckDNS recipient. Its infrastructure files are available in repository history.

A disposable Podman run built the telemetry image from `nginx:1.30.6-alpine` with OpenSSL 3.5.9 at runtime. The proxy forwarded loopback HTTPS requests to a stub receiver on a private container network. An OpenSSL 3.5.9 client verified the hostname and temporary ECDSA certificate, then received HTTP 204 from `/health` using each of these combinations.

| Client offer | Negotiated protocol and group |
| --- | --- |
| TLS 1.3 with `X25519MLKEM768:X25519` | TLS 1.3 with `X25519MLKEM768` |
| TLS 1.3 with `X25519` only | TLS 1.3 with `X25519` |
| TLS 1.2 with `P-256` only | TLS 1.2 with ECDHE P-256 |

Repeat the TLS 1.3 checks against a staging terminator with OpenSSL 3.5 or later. Set `host` to the staging hostname and `port` to its HTTPS port. For a local certificate, add `-CAfile /path/to/pilot-certificate.pem` to both commands and use the certificate's hostname for SNI and verification.

```bash
openssl s_client -connect "$host:$port" -servername "$host" -verify_hostname "$host" -verify_return_error -tls1_3 -groups X25519MLKEM768:X25519 -brief </dev/null
openssl s_client -connect "$host:$port" -servername "$host" -verify_hostname "$host" -verify_return_error -tls1_3 -groups X25519 -brief </dev/null
```

Check the negotiated group and successful certificate verification in each result. `X25519MLKEM768` combines X25519 and ML-KEM-768 to establish the shared secret. The pilot certificate was signed with ECDSA/SHA-256, and the TLS handshake used `ecdsa_secp256r1_sha256` to authenticate the server in all three cases. Post-quantum authentication would require separate support in the terminator, certificate chain and client.

NixBox telemetry uses an explicit AWS-LC-backed Rustls configuration. The client prefers `X25519MLKEM768` and accepts classical groups from servers that require them. It uses WebPKI trust roots and supports TLS 1.2 and 1.3. Release verification still needs a Cloudflare staging handshake and a handshake from the built NixBox client.

## Implementation order and verification

| Step | Work | Completion gate |
| --- | --- | --- |
| 1, implemented | Defaulted consent settings, disabling overrides, safe settings writes, and shared consent mutation. | Tests cover defaults, stale saves after opt-out, invalid settings, failed writes, concurrent writers, and consent revisions. |
| 2, implemented | Typed observations, inert handle, aggregation, and bounded HTTP transport. | Controlled local HTTP tests cover disabled collection, report serialization, opt-out, no redirects/retries, and shutdown cancellation. |
| 3, implemented | GUI/TUI settings and CLI configuration/status/preview controls. | Disclosures and offline examples are available; enabling remains gated on a configured recipient. |
| 4, implemented | Startup and both activation completion paths. | Interactive Session and CLI dispatch pass explicit handles. Attempt tokens exclude starts before consent and consume completion once. |
| 5, implemented locally | Axum ingestion, SQLite aggregates, expiry, and capacity limits. | Local HTTP tests exercise collector-to-receiver-to-SQLite delivery and schema rejection. Public infrastructure logging remains unverified. |
| 6, deployed and verified | Shared recipient, receiver/Nginx Dockerfiles, isolated NAT Compose storage and networking, DNS certificate issuance, and renewal timer. | Public HTTPS ingestion, request rejection, stored counts, and renewal checks passed. Provider infrastructure retention remains outside application verification. |

Local validation completed on 2026-10-22. `devenv shell -- just ci` passed formatting, Clippy, and 287 workspace tests, with six skipped. The receiver feature gate passed 14 telemetry tests, including collector-to-Axum-to-SQLite delivery. `devenv shell -- just gui-ci` passed all 32 GUI tests, including rendered privacy controls and copying the example report. The native desktop executable also built and stayed running without startup errors against an isolated configuration.

Initial runtime checks used temporary settings and configuration directories while the recipient was unset. The actual TUI displayed the disclosure and example, and refused enablement without a recipient. The CLI status command made no network calls under `strace`; status, preview, and that refused opt-in created no settings file. The receiver executable returned 204 for health and the CLI-generated example report, 400 for malformed JSON, and 413 for an oversized body. Its SQLite file had mode `0600`. These checks used localhost and do not verify public hosting or enabled release-package behavior.

Deployment validation also completed locally on 2026-10-22. Both Dockerfiles built with Podman in Docker image format. The Docker Compose CLI validated the JSON and ran the stack against Podman's local API with isolated volumes and loopback host ports. HTTP served an ACME challenge file, and Nginx switched to HTTPS after a temporary certificate was installed. Curl trusted that certificate explicitly; no public certificate was requested. Through Nginx, health and valid reports returned 204, malformed reports 400, oversized bodies 413, and unknown paths 404. Requests produced no Nginx log output. After receiver recreation, Nginx resolved the replacement and the same SQLite volume contained two aggregate groups with total count four. The receiver ran as UID 10001 with mode `0600` storage, a read-only root filesystem, dropped capabilities, and no published port. ShellCheck, Compose validation, and systemd unit syntax checks passed. The 287 workspace tests, 14 telemetry tests, and 32 GUI tests passed after configuring the shared recipient and version 2 consent. The CLI displayed that recipient, persisted explicit opt-in and opt-out in temporary settings, and suppressed delivery in the development build. Its status command still made no network calls. These local checks preceded the public deployment and version 3 consent recorded above.

Release validation on 2026-10-23 integrated telemetry with the published 0.4.1 changes and bumped all seven crates to 0.4.5. The workspace build, formatting, lint, 297 workspace tests, 14 telemetry tests, 33 native GUI tests, native GUI build, and Nix build-limit check passed. Six workspace tests remain skipped by their existing conditions. The GUI and CLI flake packages evaluate to version 0.4.5. The actual desktop Settings page displayed the disclosure, forwarded HTTPS recipient, Off selection, and example-report control; its off-state run made no internet socket calls under `strace`.

The release TUI, using temporary settings with explicit version 3 consent, delivered one `app_started` counter to the public receiver. SQLite held exactly that release/interface counter with total one. Opting out through the TUI persisted the change, and a separate release CLI read the saved Off state. Fresh, opted-out, development, and all four environment-suppressed CLI runs made no internet socket calls. The enabled CLI status command also remained offline. One eligible short CLI command started hostname lookup but its report did not reach the receiver within the 100 ms shutdown budget; delivery remains best effort and does not delay command exit beyond that budget. The synthetic TUI row was removed after verification, leaving no test aggregates. Both telemetry containers and the renewal timer were healthy; all six SlideSage container identities, start times, restart counts, and configuration checksums still matched the deployment baseline, and its public site returned HTTP 200.

Extend existing config, Session, CLI, TUI, and GPUI tests when collection changes. Cover legacy deserialization, explicit consent versioning, save races, malformed settings, disable during a pending request, rapid disable/enable, full queues, timeout, non-success responses, and shutdown deadlines. Use a serializer/schema assertion with sensitive sentinel strings to guard against accidental inclusion of labels, paths, search text, or errors. Automated tests must never use the production receiver; maintainer deployment checks above send synthetic data explicitly.

Run `just ci` and `devenv shell -- just gui-ci` when implementation changes exist. Verify traffic at the controlled receiver and at the process network layer for fresh, opted-in, and opted-out runs. Exercise launcher and askpass exclusions, overrides, debug/CI/VM suppression, and a second open instance with stale settings. An offline build alone cannot establish the privacy behavior of the shipped binaries.

User and development docs describe the current controls, recipient, and receiver. Keep public-deployment checks separate from local validation. Record hosted retention evidence before distributing delivery in a release.
