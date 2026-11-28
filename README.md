# Chunk

## Installing Vanilla instances

Select a Vanilla instance and click **Install** in its details, editor, or context
menu. The existing **Download Queue** dock shows the current stage, file counts,
and downloaded bytes, with **Cancel** and **Retry installation** actions. Verified
files are reused on retry. Progress stays with the instance when navigating, and
completed status is restored after restarting Chunk. Stage percentages are shown
when totals are available; no guessed overall percentage is displayed.

Fabric, Forge and Quilt installation are unavailable.

## Launching and stopping instances

After installing a Vanilla instance and selecting a compatible Java executable in
**Instance Settings → Java & Memory**, click **Launch** in the existing details
panel, editor header, or instance menu. Chunk saves the instance settings and runs
the existing launch preparation and process services asynchronously. Missing
files, incompatible Java, preparation errors and process failures are shown in
the instance interface; **Retry launch** is available after a failure or crash.

The button shows **Starting…**, then **Stop** while the process runs, and
**Stopping…** after a stop request. Stop uses graceful shutdown with the process
service's force fallback. Process status stays associated with the stable
instance ID when navigating; different instances can run independently. Active
instances cannot be deleted, duplicated, reinstalled, or have their installation
version/loader changed. The details panel includes selected Java, process status,
PID while running, and the last process result. Closing Chunk requests process
cleanup through its existing process manager.

Launch authentication still uses its existing backend placeholders; account
management below does not change Minecraft launch configuration. Minecraft output is displayed in its dedicated Logs window;
the bottom Console contains launcher diagnostics only.

## Minecraft Logs window

Chunk opens one separate native **Minecraft Logs** window when launch preparation
hands a process request to the existing process manager. It displays real stdout
and stderr with UTC capture timestamps, process state, PID, final exit code or
signal, and errors. Closing it does not stop Minecraft. The sidebar **Logs** entry
always opens or focuses the same window without navigating away from the current
launcher workspace, including before any game has launched. With no process
history, it shows a centered ASCII terminal and **RUN AN INSTANCE FIRST** message.
Launching replaces that empty state with live output. After processes exit, their
retained output and exit information remain selectable, including after reopening.
The instance menu's **View logs** action opens the same window; the editor's
existing Logs tab now links to it instead of displaying prototype game messages.

Use the instance selector to switch streams. Search is case-insensitive;
**Clear visible output** hides existing chunks for that run without modifying the
captured history, and **Auto-scroll** follows new output when at the bottom.
Search, clear position and scrolling preference stay independent per instance
when switching or reopening. A new run resets that instance's view controls.

The process service remains the sole output collector. Its existing per-run
1 MiB / 4096-chunk limit applies, with explicit dropped-byte notices. The window
virtualizes at most 8192 rows and splits long lines near 4096 bytes. Output is a
plain-text log view, not an ANSI terminal emulator; independent stdout/stderr
writes can only be ordered by capture arrival. Histories are in memory, and a
new run replaces the previous run in the selector. Native multi-window support
is required; unsupported backends report an error instead of embedding game logs
in the launcher.

The existing bottom **Console**, **Download Queue**, and **Debug** tabs remain.
Console records launcher startup, launch/stop requests, process lifecycle and
storage/folder diagnostics, with a message filter and bounded 64 KiB / 512-entry
buffer. It receives no Minecraft stdout/stderr and executes no game commands.

## Microsoft accounts

The **Sign in with Microsoft** button is available in the launcher sidebar and
the **Accounts** page. It uses Microsoft's device authorization flow: a browser
opens to Microsoft's verified sign-in page, and Chunk displays the code to enter.
Microsoft, Xbox Live, XSTS, Minecraft ownership and Minecraft profile checks must
all succeed before an account is added. Loading, cancellation, provider errors,
and secure-save failures are displayed on the Accounts page. Account operations
run on workers and can be retried; no password or client secret is collected.

**Live sign-in is unconfigured until Chunk has its own real public client ID.**
Set `CHUNK_MICROSOFT_CLIENT_ID` to the registered application's public UUID before
starting Chunk. It can also be supplied in the build environment. Enable public
client/device-code support and the required Xbox/Minecraft API access for that
registration. No default, borrowed client ID, or embedded secret is provided.
See [Microsoft's device authorization documentation](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-device-code).

Accounts can be added, selected independently of instances, refreshed, and signed
out with confirmation. Adding another account preserves the current selection;
signing out the selected account clears selection. Selection and public profile
metadata persist in `Chunk/accounts.json`. Saved accounts show **Refresh needed**
after restarting until the full authentication chain is verified again. Missing
or locked OS credentials are reported without changing account metadata.

Only the Microsoft refresh credential is persisted, through Windows Credential
Manager, macOS Keychain, or Linux Secret Service using the added `keyring` crate.
Public JSON stores no tokens. Credential rotation uses fresh references and safe
metadata writes; failures preserve existing accounts. There is no plaintext
fallback. Linux requires a running, unlocked Secret Service/keyring session.
Local sign-out removes Chunk's stored credential, not the browser's Microsoft
session. The account service does not switch credentials of already-running games.

Avatars are cropped from the authenticated Minecraft profile's official Mojang
skin texture and rendered with nearest-neighbor scaling. Only the official
texture HTTPS host is fetched, without authentication headers. Skin downloads
are bounded, optional and asynchronous; missing textures show an explicit `?`
marker rather than a fabricated skin. No third-party avatar service is used.

Tests mock HTTP and the credential vault and use temporary metadata directories;
ordinary tests never sign in or modify the real OS credential store. Live sign-in
has not been tested without a configured application ID. This account-management
interface does not yet supply its tokens to Minecraft launching; the existing
launch/process behavior is preserved.

## Instance Java & Memory settings

The existing Java runtime dropdown uses discovered Java installations and displays
version, vendor, architecture, executable path, managed/external ownership, and
compatibility with the instance's actual Minecraft metadata. **Detect / Refresh**
runs discovery in the background. **Browse** accepts an executable path to validate
and add to the dropdown. Compatibility checks reuse the backend's conservative
exact-major policy; unavailable metadata is shown as unconfirmed.

Each instance stores its selected executable path independently. Missing runtimes
and incompatible choices remain selected with a warning. Existing index-based
settings retain a read-only legacy path mapping until the user explicitly selects
a runtime. Neither discovery nor successful installation selects a replacement.
Memory allocation controls keep their existing range and behavior.

The same page installs Temurin Java 8, 17, or 21 with stages, byte progress,
cancellation, errors, and retry. Successful installation refreshes the list;
select the installed executable explicitly to use it. Only registered managed
runtimes offer removal. Removal requires confirmation and is blocked if any
instance selects a path within, or an alias into, that runtime. Selection is also
blocked while that runtime is being removed. External Java installations are
never offered for deletion.

## Java runtime backend

`minecraft::java` exposes asynchronous `discover_runtimes` and `runtime_by_path`
operations. Discovery accepts explicit executable paths and can adapt the current
saved executable-path settings (and legacy indexes) through `DiscoveryOptions::from_settings`. It also searches
JAVA_HOME/JDK_HOME/JRE_HOME, PATH, common system directories, and the centralized
Chunk `java/` directory. It does not create runtime directories or change settings.

Runtime probes use `-XshowSettings:properties -version` with a 10-second timeout
and a 64 KiB output limit per stream. Windows probes are hidden, and configured
`javaw.exe` paths use the sibling console executable when available. Results
include executable aliases, version, vendor, architecture, usability, detection
sources, and diagnostics.

Compatibility is separate from discovery: `validate_runtime` requires the exact
Java major declared by Minecraft metadata and rejects early-access builds.
Missing requirements remain unconfirmed; newer Java majors are not assumed to
work. `suitable_runtime` additionally requires the host architecture, preferring
configured runtimes, then Chunk-managed runtimes, then other discoveries, with
the newest patch within a priority. The discovery backend does not install Java or launch Minecraft. Its snapshots
are consumed by the Java & Memory settings controller.

## Managed Temurin installation backend

`minecraft::java_install` retrieves current stable Eclipse Temurin releases from
[Adoptium's official API](https://api.adoptium.net/q/swagger-ui/) for Java 8, 17,
and 21, on Windows, Linux, and macOS with x64 or ARM64 where packages are
available. `RuntimeRequest::host(major)` defaults to a JRE; set its `image` to
`ImageType::Jdk` to request a JDK instead. An unavailable combination returns a
clear error rather than substituting a different architecture or Java major.

The asynchronous operations are `fetch_releases`, `install_runtime`,
`install_release`, `list_managed_runtimes`, `installed_major`, and `remove_runtime`.
Task handles expose progress, completion, errors, and cooperative cancellation.
A normal runtime request first reuses a valid matching installation, including
offline. Use `install_release` to install a specific returned release.

Archives use metadata-supplied official Adoptium GitHub release URLs, with HTTPS
redirects restricted to GitHub's release asset CDN. Downloads stream through the
existing transfer service with SHA-256 and size verification. ZIP is used on
Windows and tar.gz on Linux/macOS. `tar` and the direct `flate2` dependency provide
the missing tar/gzip readers; ZIP and cryptographic support were already present.

Verified archives are cached in `Chunk/cache/java/`. Runtime payloads and an
ownership/integrity record live in `Chunk/java/<runtime-id>/`. Files are extracted
into temporary staging, checked for unsafe paths and entries, and verified using
the existing Java probe before publication. Contained archive links become
independent copies; executable permissions are retained on Unix without setuid
bits. Failed attempts clean staging, preserve other installations, and keep valid
cached archives for retry. Existing runtime directories are never overwritten.
Removal requires matching ownership metadata and operates only inside Chunk's
managed Java directory; external configured installations are never removed.

The backend does not change Java settings or launch Minecraft; the Java & Memory
page invokes its asynchronous operations and keeps runtime selection explicit. Ordinary tests use mocked metadata/downloads and temporary
storage. An optional live Java 21 install/reuse/removal check can be run with:

```text
cargo test live_temurin_installation -- --ignored --nocapture --test-threads=1
```

It uses only temporary Chunk storage, runs the actual downloaded Java version
probe, and removes its data when done. All default `cargo test` runs stay offline.

## Live Vanilla installation smoke test

From the project directory, run:

```text
cargo test live_vanilla_installation -- --ignored --nocapture --test-threads=1
```

This explicitly opted-in test installs the official Minecraft Java **1.21.8**
release through the real installation coordinator, then installs it again to
check verified resource reuse. It prints stages and progress, checks the client,
libraries, native archives and extracted files, asset index, asset objects, and
the completed installation receipt. It also checks that reused resource sizes
and modification times remain unchanged.

The first pass downloads the full set of required files and can take several
minutes and hundreds of megabytes. Network access to the official Minecraft
services is required. Each pass has a 30-minute deadline. To test another official
release, set `CHUNK_SMOKE_VERSION` in the environment before running the same
command; overrides are checked against the official manifest.

Storage is an exclusively created directory under the operating system's
temporary directory, with a stable test instance ID inside it. The test never
discovers or uses the real Chunk data directory. It cancels and drains any active
installation before deleting its storage, including when assertions fail. As
with other in-process cleanup, forcibly killing the test process or losing power
cannot run its cleanup handler.

Ordinary `cargo test` skips this live test and needs no network access. No UI or
launching is involved.

## Launch configuration (backend only)

`minecraft::launch::prepare_launch(paths, instance_id, options)` returns a
background task. Poll `try_complete()` to obtain a `LaunchConfiguration`; it
contains the Java executable, working directory, ordered classpath, JVM and game
arguments, and a final `Vec<OsString>` suitable for Rust process arguments. It
does not execute Minecraft, download anything, or change instance settings.

Preparation requires a completed Vanilla installation, cached version metadata,
verified client/libraries/assets/native extraction, and an explicitly selected,
usable Java runtime matching the metadata requirement and host architecture.
Older metadata without a Java requirement is rejected rather than guessed.
The instance's existing memory allocation supplies the maximum; the backend
minimum defaults to 512 MB and can be supplied through `LaunchOptions`.
The low-level preparation API retains explicit offline defaults for backend
callers and fixtures. Launcher UI launches always require the selected,
authenticated Minecraft account; they never fall back to an offline identity.

Modern rule-based argument arrays and quoted legacy argument strings are
supported. User JVM arguments retain their values; conflicting memory,
classpath, native-path or alternate entry-point options return errors. Optional
logging configuration is used when already installed under `assets/log_configs`;
otherwise the result includes a warning and uses Minecraft's default logging.
The existing instance Launch actions consume this backend through `LaunchManager`.

## Process execution (backend only)

Pass a completed `minecraft::launch::LaunchConfiguration` to
`minecraft::process::ProcessManager::start`. It immediately reserves the stable
instance ID and returns a `ProcessHandle`; validation, process creation, output
capture and exit monitoring run on a worker. `snapshot()` reports state, PID,
timestamps, exit status and errors. `output_since()` exposes sequence-numbered
stdout/stderr byte chunks consumed by the dedicated Logs window. Arguments go directly
to Rust's process API, with the instance game directory as the working directory.
Windows batch scripts are rejected to prevent implicit shell execution.

Output is retained without subscribers, including after exit. The default ring
buffer holds up to 1 MiB / 4096 chunks per run, evicting the oldest output with
explicit dropped-byte counters. Each stream retains its byte order; ordering
between independent stdout/stderr pipes reflects capture order. Chunks can split
lines and UTF-8 sequences. This is bounded in-memory history, not a disk log.
Terminal records remain until explicitly forgotten or replaced by another run;
existing handles keep their original run's snapshot and output.

`stop()` asynchronously requests a graceful close (SIGTERM on Linux/macOS,
[WM_CLOSE](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-close) for
windows owned by the child on Windows). Unsupported graceful stops and expired
timeouts fall back to force termination; `terminate()` requests force directly.
User-requested stops finish as Exited, with termination details retained; other
nonzero/signal exits are Crashed. Creation, capture and monitoring errors are
reported as Failed. A bounded drain timeout closes inherited output pipes if
descendants keep them open after the tracked process exits. Descendant processes
are not tracked or terminated as a process tree.

Keep the manager alive while using its processes. Dropping its last clone
requests force termination; workers reap children and close pipes before
publishing a terminal state. Start/stop methods schedule work; poll the returned
handle to observe completion. Tests use this project's test executable as the
child, including hidden Windows window fixtures for shutdown tests, without
Minecraft, Java, network access, or real instance data. Run them with:

```text
cargo test minecraft::process
```

Instance Launch/Stop actions consume this backend through `LaunchManager`.
The dedicated Minecraft Logs viewport consumes process output.

## Authenticated launching

Launch captures the currently selected Accounts profile before starting background
validation. The existing authentication service checks Minecraft entitlement and
profile, refreshes expired or rejected access tokens through the Microsoft/Xbox/
Minecraft sequence, and rotates refresh credentials in the OS credential store.
Minecraft access tokens remain in memory. Missing accounts, revoked credentials,
missing ownership and mismatched profiles block launch and offer an Accounts link.

Verified username, UUID, access token, client ID and Xbox user ID (when supplied)
populate both modern arguments and legacy sessions. Each process snapshot retains
its original account identity; selecting another account cannot retarget a pending
launch or running process. Launch debug formatting omits arguments and credentials,
and captured stdout/stderr redact the launch access token, including split reads.

`CHUNK_MICROSOFT_CLIENT_ID` remains configurable and must identify a real registered
public application with the required Microsoft/Xbox/Minecraft access. No client ID
is bundled. Live sign-in and authenticated Minecraft launch remain unverified
until that registration is supplied and tested; automated tests use mocked HTTP,
an in-memory credential vault and test child processes without real credentials.
