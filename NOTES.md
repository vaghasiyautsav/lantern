# Lantern — Agent Notes

Read this first. It is the shared brief for anyone working on this project,
on any machine. Keep it current: when you finish meaningful work, update the
**Status** section here.

## What this is

Lantern is a **serverless LAN messenger**: encrypted chat + resumable file
transfer between machines on the same network. No server, no accounts, no
cloud. Rust engine, native shells per platform. Personal, educational
project. Inspired by IP Messenger (ipmsg.org); reimplements the idea, not
the code.

**Personal, educational, not for public use or distribution.** It is not a
product, it is not supported, and it is not meant to be handed to anyone as
something to rely on.

**But the GitHub repo is still public**, and intent is not a setting.
Checked again on 18 Aug 2026, the API reports `"visibility": "public"` and
it clones anonymously. Until that is changed in the repo settings — which
only the owner can do — treat everything committed here as world-readable:
no host names, no LAN addresses, no tokens, no packet captures with real
endpoints. When it is flipped to private, correct this paragraph.

## Where things live

- **GitHub (canonical):** `vaghasiyautsav/lantern` — **public**, see above.
- **Mac working copy:** `~/dev/lantern` (push/pull from here).
- **Design doc:** `design/DESIGN.md` — architecture + Wisp protocol spec.
  Every protocol/architecture decision traces here; §11 logs review fixes.
- **Brand:** `brand/Lantern-Brand-Guide.html` + `design/icon-philosophy.md`.

## Two machines, one repo — read before you touch anything

Lantern is built from **both** working copies: this Mac and the Ubuntu box.
Another agent may be editing the same files right now. On 18 Aug 2026 two
sessions independently built a refresh button, a clear-conversation flow, a
transfer-rate readout and an updater the same afternoon; reconciling that
cost more than the features did. So:

1. **Fetch before you write, not just before you push.**
   `git fetch origin && git status -sb`. If you are behind, fast-forward
   first (`git merge --ff-only origin/main`) so you are writing against
   what's real. Read `git log --oneline HEAD..origin/main` — that list is the
   other machine telling you what it just did.
2. **Fetch again immediately before pushing.** If origin moved while you
   worked, merge it, re-run the gate (`cargo test --workspace --exclude
   lantern-gtk`, `cargo clippy`, plus the shell you touched), and only then
   push. A rejected push means somebody else's work is sitting there — never
   `--force`.
3. **Prefer your own platform's shell.** A Mac session owns
   `apps/macos-native`; a Linux session owns `apps/linux-native`. Neither can
   compile the other's (no GTK4 on macOS, no swiftc on Linux), so a shell
   edited blind is a guess. If both sides did edit one, **the version that
   was actually built and run on that platform wins** — that is how the
   18 Aug collision was settled.
4. **Put shared behaviour in `lantern-core`, once.** Two shells solving the
   same problem separately is the collision above in miniature. Core is also
   the only place both machines can test.
5. **Commit and push in small pieces.** Every hour of unpushed work raises
   the odds of a conflict in exactly the file the other agent is in.
6. **Say what you are mid-way through** in the Status section below before
   you stop. That is the only channel between the two machines.

## Status (last update: 9 Nov 2026 — see "31 Oct 2026" and "9 Nov 2026" below)

**Working, tested:** engine — signed-beacon discovery (see the 17 Aug fix
below — cross-machine discovery was broken until then), identity-pinned
QUIC/TLS 1.3 sessions, chunked resumable BLAKE3-verified transfer (survives
kill -9), TOFU trust with safety words, SQLite history, **presence**
(`PeerView.online`, offline after 3 missed heartbeats — DESIGN §4.2),
**history deletion** (per message or whole conversation, local only, WAL
checkpointed), **live transfer speed + ETA** (`CoreEvent::TransferProgress`,
`core::rate`), **update from GitHub** (`core::update` +
`packaging/update.sh`, also the standalone `lantern-update`), **look-again**
(`BeaconType::Ping` via `core.refresh()` / `POST /api/refresh`, behind a
refresh button in every shell). 49 tests workspace-wide, clippy
clean. Shells: **native SwiftUI app** (macOS, runs on Utsav's Mac), **native
GTK4 app** (`apps/linux-native`, links core directly), localhost web GUI
(`lantern-gui`, also the SwiftUI shell's local API), CLI. Installers:
`install.sh` (mac+linux), `packaging/make-dmg.sh`, `packaging/make-deb.sh`.
Icon: the **laltain** (final, user-approved — do NOT redesign unasked).

**Three rules the new features encode** — they cost real debugging, so don't
undo them:

1. **Deleting is local, and says so.** Wisp has no delete-for-everyone
   frame. Every string in every shell says "this machine"; none imply the
   peer's copy goes too. Deletion also checkpoints the WAL — `secure_delete`
   zeroes the freed page, but `lantern.db-wal` keeps the *old* page image, so
   without the checkpoint deleted message text is still greppable on disk.
2. **`send_file` returns as soon as the offer is away**, then streams in a
   spawned task. It used to return after the last byte, which meant no shell
   could learn the xid until the transfer was already over — a progress bar
   was impossible by construction. Failures after the offer arrive as
   `FileSent { ok: false }`, not as a return value.
3. **An update never touches uncommitted work.** A dirty checkout is refused
   with the reason. The updater runs detached (`packaging/update.sh`) because
   it replaces the binaries the app is running from — Linux refuses to write
   a busy executable at all — and `install.sh` therefore installs by
   copy-then-rename and stages `Lantern.app` before swapping it in.

**Linux is now a first-class working copy** (`~/dev/lantern` on the Ubuntu
box), not just a build target — engine, CLI, doctor and the GTK app all
build and run there.

**Next, in order:** (1) confirm the first green CI run and try the Windows
zip on a real Windows machine; (2) Phase 4 core depth (FTS search, durable
offline queue); (3) shell parity screens (transfer center, log viewer,
palette — DESIGN §5.3); (4) ipmsg compat bridge (Phase 7 — start with a
packet capture session); (5) a native Windows shell, if the .exe proves
useful.

**GTK shell:** per-message delete and the update panel are both in now
(31 Oct). **A Mac can compile it**: `brew install pkgconf gtk4`, then
`PKG_CONFIG_PATH=/opt/homebrew/lib/pkgconfig cargo build -p lantern-gtk` —
it even runs, on GTK's own macOS backend. That's a compile-and-smoke check,
not a substitute for running it on the Ubuntu box.

## CI — `.github/workflows/ci.yml` (18 Aug 2026)

Five jobs: `check` (test + clippy, the bar above, with `-D warnings` on the
clippy invocation only — putting it in `RUSTFLAGS` would fail the build on a
*dependency's* warning), `linux` → `.deb`, `macos` → `.dmg`, `windows` →
`.zip` (cross-built on Linux by `packaging/make-windows.sh`), and
`windows-msvc`, which builds natively and ships nothing — it proves the
engine compiles with Microsoft's toolchain, a different claim from "we can
package it". Tagging `v*` publishes the three packages to a GitHub release
via the preinstalled `gh`, so no third-party release action and no extra
token.

The matrix also closes a hole this project keeps falling into: a Mac session
cannot compile `apps/linux-native`, a Linux session cannot compile the
SwiftUI shell, so either can ship a shell it never built. CI compiles all
three.

**Windows had never been compiled before this.** There is no native Windows
shell, so that job builds the engine, CLI, doctor and web interface, and not
`lantern-gtk` (GTK4 on Windows needs msys2/vcpkg — separate work). Three
things were fixed to give it a chance:

- `hostname()` now reads `COMPUTERNAME` on Windows. `HOSTNAME` is a Unix
  shell variable, so Windows would otherwise have shipped the exact
  "unknown" bug just fixed for macOS.
- `user_download_dir()` uses `USERPROFILE`; Windows has no `HOME`, so the
  function returned `None` and files would have gone to the data directory.
- `SO_REUSEPORT` was already cfg-gated in `lantern-discovery`, and
  `lantern-discovery` cross-checks clean for `x86_64-pc-windows-gnu`.

`rusqlite` is vendored and builds SQLite from source under MSVC, so no
system SQLite is needed. Whether it links and runs under MSVC is what the
first CI run answers.

**It also builds without CI, and did.** `bash packaging/make-windows.sh`
cross-compiles from this Mac (or the Ubuntu box) with
`x86_64-pc-windows-gnu` + mingw-w64 and stages
`dist/lantern-windows-x64.zip` — the three exes, a `Start-Lantern.cmd` that
launches the engine and opens `localhost:3999`, and a README (CRLF, because
Notepad renders LF-only text as one line) that says there is no native
window yet. 52 s, clean, first attempt, on arm64: `ring` and bundled SQLite
both build under mingw, and the interface is a browser rather than a native
toolkit. So the gnu target links today; MSVC is what CI still has to prove.
The CI job ships the same package rather than three bare .exes — without a
launcher the first thing a person meets is a console that appears to do
nothing.

**Still untested on real Windows.** It compiles and packages; nobody has
double-clicked it.

*(GTK app polish — unread badges, verified badge, drag-drop — was item 2 and
is done; see below.)*

## Crate map

```
lantern-proto/       wire format: beacon codec, control frames. No I/O.
lantern-crypto/      Ed25519 identity, BLAKE3 fingerprints, safety words.
lantern-discovery/   UDP beacons: send fan-out, receive, replay filter.
  src/net.rs         which addresses a beacon must go to. Read this first
                     for anything shaped like "peers don't show up".
lantern-transport/   QUIC endpoint, identity-pinned mutual TLS.
lantern-store/       SQLite: peers, messages, transfers.
lantern-core/        orchestration. Roster, sessions, transfers, events.
lantern-cli/         `lantern` (headless) + `lantern-doctor` (diagnostic).
lantern-gui/         localhost web interface.
apps/macos-native/   native SwiftUI shell.
apps/linux-native/   native GTK4 shell (crate `lantern-gtk`).
```

Shells live under `apps/` — one folder per platform, named for the platform
rather than the toolkit. `apps/linux-native` is a workspace member like any
crate; only its folder moved, so the package and binary are still
`lantern-gtk`.

**One core, several shells.** If you find yourself putting protocol logic,
file I/O policy, or a trust decision in a shell, it belongs in `lantern-core`.

## Invariants — do not "simplify" these away

Each exists because the alternative was tried or was found exploitable in
review. `design/DESIGN.md` §11 has the full reasoning.

1. No decoder may panic on hostile input. A network-reachable panic is a
   release blocker.
2. The beacon signature covers the **header**, not just the payload —
   otherwise a captured HELLO is replayable as a BYE that evicts the victim
   from every roster on the link, signature still valid.
3. `boot` is compared for **equality**; `seq` is ordered within a boot.
   Ordering `(boot, seq)` lexicographically blackholes a peer forever after
   roughly half of all restarts.
4. The roster keys on the Ed25519 identity, never on IP address.
5. Identity is what the TLS certificate **proves**, not what a frame claims.
   A `Hello` disagreeing with the cert must close the connection.
6. Beacons go to **every interface's directed broadcast**, not only
   `255.255.255.255`. See `lantern-discovery/src/net.rs`.
7. Nothing connects off the local link **on its own**. No check at launch, no
   polling, no telemetry, no remote resource fetched by the message renderer.
   The single exception is an update a person explicitly asks for — by
   clicking Update and confirming, or by running `lantern-update` — and even
   then the network step happens in `packaging/update.sh`, not in the app's
   own code. Nothing schedules that. Do not answer "how do I ship updates?"
   with a background checker, and do not add a second network path.

**Amended 18 Aug 2026** (owner asked for an in-app updater; original wording
allowed no update path inside the app at all). What the wording protects is
unchanged: Lantern must never reveal who is running it, from where, or how
often, to anyone the user didn't decide to talk to. A fetch that happens only
when someone clicks a button, in a script the app hands off to, keeps that.
An automatic one wouldn't — so if a future session is tempted by "just check
once a day in the background", the answer is still no.
8. Received paths are normalized and confined to the destination root.
9. The macOS app is **signed as `local.lantern.gui`** (ad-hoc is enough) in
   every script that builds it — `install.sh` and `packaging/make-dmg.sh`.
   macOS matches the Local Network switch by code-signing identifier, and
   swiftc alone signs it as the executable's name. Unsigned, the switch can
   read On while every outgoing message fails (9 Nov 2026).

## Fixed 17 Aug 2026 — LAN discovery never left the machine

**Symptom:** Linux and macOS both running Lantern on one network, neither saw
the other. Empty roster, no error, no log line.

**Cause:** beacons were sent only to `255.255.255.255` — the *limited*
broadcast, which the kernel emits on exactly **one** interface, whichever the
routing table picks. With `docker0`, `virbr0`, a VPN, or both Wi-Fi and
Ethernet up, that is usually not the LAN. `sendto` returns success either
way, so it failed silently. DESIGN §4.1 already specified per-interface
directed broadcast; the code never did it.

**Fix:** `lantern-discovery::net` enumerates interfaces and beacons to each
one's directed broadcast (`ip | !netmask`) plus `255.255.255.255`, cached
30 s. Socket binds `SO_REUSEADDR`+`SO_REUSEPORT` (without them a second
instance hits EADDRINUSE and a macOS `TIME_WAIT` socket blocks restart for
two minutes — which reads as "discovery stopped working"). Send failures are
now reported instead of discarded. `lantern-cli --broadcast` defaults to
true, matching the GUI shells. New `lantern-doctor` binary.

**Verified:** unit tests for /24, /16, /22, /32; two `lantern-doctor`
instances on one host discover each other.

**Verified 17 Aug 2026 on the Linux box** (Ubuntu 24.04) — and that machine
is the exact shape the bug needed, so the result counts for something.
`lantern-doctor` enumerated three interfaces: loopback, Wi-Fi on a /24, and
**a `docker0` bridge on a /16**.

That docker bridge is the whole point. With it up, the old
limited-broadcast-only code had a live chance of putting every beacon on the
bridge and nothing on the LAN. Beacon targets now come out as the Wi-Fi
subnet's directed broadcast, the docker bridge's, and `255.255.255.255` —
all sends `ok`. Two `lantern-gtk` instances on that host discovered each
other, and a third (`lantern-cli`) delivered messages to one of them over
QUIC.

Run `lantern-doctor` yourself for the live numbers; they are deliberately
not pasted here, because this repo is public.

**Linux ↔ macOS confirmed, both directions, 17 Aug 2026.** The Mac came onto
the network later the same evening and the pair worked without further
changes: the Mac's roster picked up the Linux instances, and `lantern-doctor`
on the Linux box heard both Mac instances (the Mac was running two, on 3939
and 3940). The doctor's own verdict — "This machine hears other Lantern
nodes. Discovery works here." The long-standing gate on this fix is closed.

**Changing discovery or transport? The failure mode is silence, not an
error.** Tests will not tell you it works — run `lantern-doctor` on two
machines and record the result here.

**Do not trust `lantern-doctor` on a port a live instance already holds.**
It binds `SO_REUSEPORT`, so it joins that port's reuseport group and the
kernel hands each incoming datagram to *one* socket in the group. Running
the doctor on 3939 next to a running app made it report "distinct peers
heard 0" while the app's own roster was filling normally. Give the doctor a
free port, or stop the app first.

## Linux shell — 17 Aug 2026

Moved `crates/lantern-gtk` → `apps/linux-native`, so both native shells sit
under `apps/` named for their platform. It is still an ordinary workspace
member and the package and binary are both still `lantern-gtk` — `install.sh`,
`make-deb.sh` and the `.desktop` entry needed no change.

Roadmap item 2 (GTK polish) is done:

- **Verified badge.** `lantern_core_is_verified()` in the shell was a stub
  returning `false`, so the tick never appeared no matter what the user
  verified. It now calls `Core::is_verified()`, which existed all along.
  The tick means safety words were compared out of band — never merely
  "the transport is encrypted". Do not weaken that.
- **Unread badges.** Per-peer counts in `UiState.unread`, incremented when a
  message or file offer lands for a peer that is not the open conversation,
  cleared on selection.
- **Drag-drop.** A `DropTarget` on the conversation accepts `FileList` and
  `File` and routes to the same `send_path` the paperclip uses, so a dropped
  file and a picked file take one code path. Local paths only — invariant 7.

### Conversation UI — 18 Aug 2026

The thread is now **two-sided**: our own messages sit right with a stronger
bubble tint, the peer's sit left, each with a coloured initials avatar, the
time, and — on ours — a delivery tick. Both bubble tints derive from the
theme's own foreground via `alpha(currentColor, …)`, so they track light and
dark without a hardcoded palette, and laltain green stays reserved for the
mark.

**Note for whoever does the macOS side:** the SwiftUI shell is *not*
two-sided. `MessageRow` gives every message an avatar and a trailing
`Spacer()`, so incoming and outgoing both sit left, Slack-style. The shells
genuinely differ here now. Bringing the Mac across is a straight port of the
layout below; the avatar colour and initials helpers were written to match
`Lantern.swift` exactly (same six colours, same first-four-character sum) so
one peer looks identical on both.

Also carried over from the Mac shell: avatars in the roster, the peer's
`host · addr` in the conversation header, the verify button reflecting
verified state, the numbered two-column safety-word grid, a proper empty
state, a transient error banner (`flash`), and a desktop notification in
place of the Mac's dock badge — sent only when the window is not already
focused.

**Transfer speed.** `CoreEvent::TransferProgress { xid, outgoing, bytes,
total }` is emitted per chunk in both directions; the file card reads
"12.3 MB of 50.0 MB · 8.4 MB/s". The event deliberately carries **no rate** —
the shell knows when it last painted and the core does not, so the shell
divides. Repaints are throttled to 250 ms, which doubles as the interval the
rate is measured over; the smoothing is a 0.7/0.3 EMA because raw per-chunk
deltas are unreadable. On the receive side progress counts *verified* bytes,
so it can only advance on data that passed its hash.

**Refresh — `BeaconType::Ping` is now implemented.** It had a slot in the
wire format and the DESIGN §4.2 table from the start, and nothing ever sent
one. It matters because a peer only answers a beacon from someone *new* to
it, and the roster is in-memory: re-announcing at a node that already knows
us gets no reply, so "look for devices now" via `announce()` would do
nothing for exactly the peers you can already see. `Core::refresh()` sends a
Ping; a node receiving one answers with its Hello. Exposed as the header-bar
refresh button and the CLI's `/refresh`.

**Ping replies are rate limited to one per two seconds, and must stay that
way.** One broadcast Ping draws a reply from every node on the link, so
without a limit an attacker spends one packet to cost the link N — a cheap
amplifier. Signing does not help, since anyone can mint an identity.

**Clear conversation** (`Store::clear_messages` / `Core::clear_history`)
deletes one peer's messages and returns the count. **The peer row
deliberately survives**: it holds the pinned key and the verified flag, and
dropping it would silently downgrade a verified contact to first-contact
trust, so the next connection would be accepted as new rather than checked
against what we pinned. A store test covers that. The confirmation text says
plainly that this is local only and the peer keeps their copy — a "clear"
that reads like a recall but is not would be the wrong thing to be vague
about. Neither the SwiftUI shell nor the web GUI has this yet.

### Fixed 18 Aug 2026 — every Mac announced itself as "unknown"

`hostname()` tried `$HOSTNAME`, then `/etc/hostname`. **macOS has neither**:
there is no `/etc/hostname`, and `HOSTNAME` is a *shell* variable that a GUI
app launched from Finder never inherits. So it fell through to its last
resort and every Mac told the whole network its name was the literal string
"unknown" — which is what every peer then showed in its roster. Linux only
worked by landing on `/etc/hostname`.

It now asks the kernel via `gethostname(3)`, which is POSIX and answers on
both platforms, keeping the old sources as fallbacks. The short name is used
(`Some-MacBook.local` → `Some-MacBook`), matching what Linux reports for the
same machine.

`lantern-doctor` had **a second copy** of the same guess, so the tool whose
entire job is comparing two machines would have labelled the Mac "unknown"
too. It now calls `lantern_core::hostname()`; there is one implementation.
If you need the host name anywhere else, call that — do not write a third.

**App icon.** A GNOME/Wayland window is matched to its launcher by
`app_id`, and the icon comes from `<app_id>.desktop`. The app announces
`local.lantern.gtk` but `install.sh` wrote `lantern.desktop`, so the running
app got a generic fallback icon while search — which reads the file directly
— showed the right one. The file is now named for the app id, with
`StartupWMClass` covering X11. **If `APP_ID` ever changes, rename the desktop
file with it.**

Two things had to be fixed to make that work:

- The roster is rebuilt wholesale on every `PeerSeen`, which silently
  **dropped the open conversation** every time a beacon arrived. The rebuild
  now records where the selected peer landed and re-selects it, and the
  selection handler no-ops when the peer is already open (otherwise each
  beacon reloaded the same history and reset the scroll).
- `gtk::Application` is single-instance, so a second `lantern-gtk` handed off
  to the first and exited — **two instances on one machine were impossible**.
  Setting `LANTERN_DATA_DIR` now selects `NON_UNIQUE`: an explicit second
  profile gets its own process, while a plain double-click on the launcher
  still just focuses the running window.

## Received files go to the user's Downloads folder — 17 Aug 2026

They used to land in `<data_dir>/downloads`, i.e. inside `~/.lantern`. On
Linux that is a hidden directory: the file manager does not list it, so the
person who just accepted a file had no way to find it.

`CoreConfig.download_dir: Option<PathBuf>` now names the destination.
**`None` keeps the old in-data-dir behaviour, and that is deliberate** — the
integration tests pass `None` so a test run can never write into the real
user's Downloads folder. Shells pass `lantern_core::user_download_dir()`.

`user_download_dir()` reads the XDG user-dirs setting on Linux rather than
hardcoding `~/Downloads`, because the folder is localised — on a French
desktop it is `Téléchargements`, and writing to a literal `Downloads` would
quietly create a second, wrong folder beside the real one. macOS has no such
indirection. Five unit tests cover the parsing.

Two things that fell out of this, worth not undoing:

- `finalize` used a bare `std::fs::rename`, which **cannot cross a
  filesystem**. The destination is now user-configurable and may be another
  mount, so it falls back to copy-and-delete. Without that, a transfer that
  had downloaded and verified every chunk would fail at the last step.
- No shell hardcodes the destination in its UI any more; each reads `path`
  off `CoreEvent::FileReceived`, which every shell already received. A
  literal would go stale the moment the folder is configurable. `Core::
  download_dir()` is there for anything that needs the path up front.

Invariant 8 is unaffected: `sanitize_filename` strips separators and rejects
`..`, so the received name is still confined to the destination root
whatever that root is.

## Updating — `lantern-update`, never the app

`update.sh` is installed as `~/.lantern/bin/lantern-update`, with the source
checkout baked in at install time. It fetches, fast-forwards, reruns
`install.sh`, and tells you to restart. `--check` reports without changing
anything.

It exists as a separate tool because invariant 7 names update checks
specifically: an app that polls GitHub at launch tells a third party who runs
Lantern, from where, and how often — the one thing the product promises it
does not do. Putting the network access in a command a person runs
deliberately keeps the app binary honest and the README's "no accounts, no
cloud, no server" true. This was a considered decision (17 Aug 2026), not an
oversight.

Two guards worth keeping: it refuses to run with a dirty working tree
(rebasing over someone's edits loses work), and it only fast-forwards (a
merge commit made behind your back is a surprise; diverged history is a
person's problem).

`install.sh` unlinks each binary before copying it. Overwriting a *running*
executable fails with `ETXTBSY`, and since the updater normally runs while
Lantern is open, that was a guaranteed failure on the common path.

### Fixed 18 Aug 2026 — the update check could hang forever

**Symptom:** on macOS, "check for updates" left the sheet spinning and the
app looking wedged.

**Cause:** `update::git()` ran git with the environment it inherited. An
engine launched from Finder or a desktop launcher has **no terminal**, so
when git decided it needed a credential it did not fail — it blocked, on a
username prompt nobody could see or answer. `check_blocking` never returned,
so the localhost API request never returned, so the sheet spun. `ssh` could
stall the same way on a passphrase prompt, and a connection accepted but
never answered had nothing to end it either.

**Fix:** every git invocation now runs with `GIT_TERMINAL_PROMPT=0`,
`SSH_ASKPASS_REQUIRE=never`, `GIT_SSH_COMMAND` carrying `BatchMode=yes` and
`ConnectTimeout=10`, and the HTTP low-speed limits. Each turns a hang into an
error the caller can show. `packaging/update.sh` exports the same set — it
runs detached during an apply, where a silent block would leave the state
file reading "running" forever with nothing to report.

**Keep this in mind for anything that shells out** from a GUI-launched
process: the absence of a terminal turns "prompt the user" into "wait
forever". It is not specific to git.

### Windows packaging — 18 Aug 2026

The v0.1.0 release attached three loose `.exe` files, because the CI job
uploaded binaries rather than a package: a Windows user's first experience
would have been a console that appears to do nothing. CI now runs
`packaging/make-windows.sh`, the same script a person runs by hand, which
cross-builds with mingw and produces `lantern-windows-x64.zip` carrying
`Start-Lantern.cmd` and a README. The native MSVC job stays as
`windows-msvc` and ships nothing — it exists to prove the engine compiles
with Microsoft's toolchain, which is a different claim from "we can package
it".

**Versioning & packaging:** `Cargo.toml` is the single source of truth for the
version — `packaging/make-deb.sh`, `packaging/make-dmg.sh`, and `install.sh` now
parse `version` from `Cargo.toml` instead of duplicating `0.2.4` across five
places. `packaging/make-deb.sh` also uses `local.lantern.gtk.desktop` with
`StartupWMClass=local.lantern.gtk` so `.deb` installs get the laltain dock
icon on Wayland/X11 instead of a generic placeholder.

### 18 Aug 2026, evening — the ipmsg-gap batch

Measured against IP Messenger's help doc and built better where its design
was worth beating:

- **Resident background mode (Linux).** ipmsg's "popups with no window
  open" is just a resident tray process; same here now. Closing the GTK
  window hides it (`app.hold()` keeps the loop alive), the launcher click
  re-presents it via `connect_activate`, and install.sh writes an autostart
  entry that starts it hidden (`LANTERN_START_HIDDEN=1`). Notifications
  already fired when unfocused, so messages now pop from login onwards.
- **Presence.** `Core::set_presence` announces Away/Dnd + a status line —
  the beacon fields existed from day one, nothing ever set them. GTK: away
  toggle in the header; rows show away/dnd/offline and dim offline (30 s
  roster poll, since nobody beacons "I left"). PeerSeen and PeerView carry
  `state`/`status` now.
- **Unread survives restart** — counts derive from a `read` column, seeded
  at startup (`unread_counts`), cleared by `mark_read` when a conversation
  opens. RAM-only badges died with the process.
- **FTS5 search** across all conversations (`Store::search`, triggers keep
  the index in step). The input is one quoted phrase-prefix — hostile input
  is a term, never FTS syntax. **The delete trigger is load-bearing**: FTS
  keeps its own copy of the text, so without it a secure-deleted message
  stayed greppable in the index. GTK: sidebar search; a hit opens that
  conversation.
- **Transfer consent, better than ipmsg's.** Theirs gates every download on
  a click; ours integrates TOFU: verified peers fetch as before, a
  *stranger's* offer over `auto_accept_limit` (GTK: 25 MB) is held —
  `FileOfferPending` → `accept_file`/`decline_file`. Without a cap, anyone
  on the LAN could fill every disk. `reply_to_offer` is the one shared
  accept path so resume can't drift between auto and consent.

Also fixed here: `make_beacon` locked the presence mutex twice inside one
struct literal — both temporary guards live to the end of the expression,
std's Mutex is not reentrant, so every announce() self-deadlocked. If a test
run ever hangs rather than fails, look for exactly this shape.

**Not carried to macOS/web yet:** consent dialog, search UI, away toggle,
unread seeding (the core APIs are there; shells behave as before with
`auto_accept_limit: None`). ipmsg features still open: groups/multi-send,
sealed messages, inline images, offline send queue (Phase 4), cross-subnet.

### 18 Aug 2026, late — sealed, groups, inline images, offline queue

All four rode wire fields that existed since day one; no protocol change.

- **Sealed messages** (`send_sealed` / `open_message`). The receive event
  carries `sealed: true` and an **empty text** — the words are on disk for
  the shell to reveal, but must not sit in a lock-screen notification the
  seal was meant to keep closed. Opening sends `Ack{kind:"opened"}`; the
  sender's copy flips to state 2 and `MessageOpened` fires. GTK: lock
  toggle in the composer, envelope button in the thread. CLI: `/seal`.
- **Groups**: `CoreConfig.group` rides the beacon's `group` field;
  `PeerSeen`/`PeerView` carry it; roster clusters by it. `send_to_group`
  fans one line out; CLI: `/msg @group text`. GTK sets it from
  `LANTERN_GROUP` (a settings UI when someone wants one).
- **Offline queue**: **the message row is the queue.** Outgoing rows at
  state 0 are exactly what never got a delivery ack, so a beacon sighting
  runs `flush_undelivered` — re-sends with the same mid, harmless because
  the receiver's INSERT OR IGNORE dedups and still acks. No new table, no
  scheduler. Text only: files stay fail-loud on purpose.
- **Inline images** (GTK): an image *is* a file transfer — ipmsg's are too —
  so the only new thing is rendering: image extensions get a picture bubble
  (click opens the viewer), and Ctrl-V with an image on the clipboard saves
  a PNG under `<data>/outbox/` and sends it as a file. Text paste falls
  through untouched.

**Carried to the web GUI (18 Aug, night)** — which is also the whole
Windows app: seal toggle + envelope-with-open, consent banner
(accept/decline for file-offer-pending), unread seeded from `/api/unread`,
mark-read on open, presence/group in the roster, `--group` flag, and new
endpoints `/api/open/{mid}`, `/api/xfer/{xid}/accept|decline`,
`/api/search?q=`, `/api/unread`, `/api/mark-read/{id}`, `/api/presence`.
The GUI now passes `auto_accept_limit: Some(25 MB)` since it can consent.

**Carried to the SwiftUI shell (same night, edited blind from Linux —
compiled by CI's swiftc, NOT yet run on a Mac):** seal toggle in the
composer, sealed envelope + open (reloads history), opened acks mark
delivered, consent via NSAlert, sealed notifications withhold the text.
*(31 Oct: search, presence, image previews and group sections are in now —
see below.)*

## 31 Oct 2026 — "sometimes the Mac shows nobody", drag-and-drop, both shells

**Symptom:** on the Mac, the sidebar was sometimes empty with the Linux box
right there, and dropping a file on the chat did nothing.

**Discovery — four causes, all fixed in core so every shell gets them:**

1. **A restarted node was ignored.** A peer only answers a *Hello* from
   someone new to it, and its roster is in memory — so after Lantern
   restarted here (every update does that), everyone who already knew us
   stayed silent, and the sidebar waited for each of their 45 s heartbeats.
   The first beacon at startup is now a **Ping**, which everyone answers.
   `tests/rediscovery.rs` restarts a node on a port the peer never beacons
   to and fails if rediscovery takes longer than a quarter-heartbeat (it
   fails against the old code: verified).
2. **Wi-Fi drops broadcasts.** An AP sends broadcast frames once, at the
   lowest rate, unacknowledged; a sleeping Mac radio misses them routinely.
   Replies to a Ping or a newcomer now also go **straight back to the
   sender by unicast**, and each heartbeat is also unicast to every
   neighbour heard from in the last 15 min (`UNICAST_WINDOW`, cap 64).
   Unicast frames are ACKed and retried by the radio. One datagram is
   encoded once, so every copy has the same `seq` and the replay filter
   keeps one. **Unicast goes only to on-link addresses** (`net::is_on_link`:
   loopback, or inside a directly attached non-/32 subnet) — never to a
   Tailscale peer or anything else that merely sent us a packet. Invariant 7
   holds; there is a test that a TEST-NET address is never written to.
3. **Sleep and network changes.** `spawn_link_watch` ticks every 5 s: the
   wall clock running >10 s ahead of the monotonic one means we slept (the
   monotonic clock pauses in sleep on both macOS and Linux); a changed
   subnet set means the network moved. Either sends a Ping at once.
4. **macOS Local Network privacy** makes every LAN `sendto` fail with
   EHOSTUNREACH while loopback still works — which is why the old "every
   send failed" warning never fired. Discovery now tracks LAN sends
   separately (`LinkStatus::{Ok, NoNetwork, Blocked}`), the core emits
   `CoreEvent::LinkChanged`, `GET /api/link` serves it, and every shell
   shows a banner (macOS: with a button to the Local Network pane). While
   blocked it re-Pings every tick — nothing reaches the wire, so it costs
   nothing, and the roster fills seconds after someone allows Lantern.
   `install.sh`/`make-dmg.sh` now set `NSLocalNetworkUsageDescription`.

Also: `lantern-gui` **binds its localhost port before starting the engine**.
The Mac app launches an engine every time it opens; a duplicate used to get
as far as beaconing a fresh, soon-dead QUIC port before failing on the port
and exiting, and peers dialled that dead port until the next heartbeat.

**Drag-and-drop.** macOS: the drop handler sat on the window, outside the
`NavigationSplitView` — each column is its own AppKit hosting view, and a
drag over a column never reached it. It now lives inside the detail column.
And the composer is an `NSTextView` (`ComposerTextView`) instead of a
TextField, because a focused TextField's field editor accepts file drags
itself and **types the file's path into the message**; ours sends the file.
Drop on a sidebar row sends to that person. ⌘V with a screenshot or copied
file sends it. GTK: the drop target moved from the message list to the whole
conversation pane in the **capture** phase (the entry's own text drop was
taking files dropped on it), with a "Drop to send to …" overlay; rows take
drops too.

**macOS shell, also new:** sidebar search (`.searchable`, hit opens the chat
scrolled to the message), presence menu (Available / Away / Do Not Disturb —
DnD also silences sounds and banners here), presence colours and lines on
rows, group sections, unread counts seeded from the store + mark-read on
open, image previews in transfer cards with Open / Show in Finder,
Return-sends / ⇧↩-newline, an empty state that says what to check, and the
GTK env vars (`LANTERN_GUI_PORT`, `LANTERN_DATA_DIR`, `LANTERN_PORT`,
`LANTERN_TARGETS`, `LANTERN_NAME`, `LANTERN_BROADCAST`) for a second window.

**GTK shell, also new:** per-message delete (in the label's own right-click
menu, worded "from This Machine"), presence dots, the link banner, a "Look
again" button in the empty state. Search hits for sealed messages say
"Sealed message" instead of reading the words out — in GTK, macOS, and the
`/api/search` response itself.

**Updater:** "Check for Updates" counted `HEAD..upstream`, so a machine whose
checkout had been pulled but not rebuilt — this Mac, where the checkout *is*
the dev copy — was told "up to date" while running old code. It now counts
from the **running build's commit**. `install.sh` writes
`~/.lantern/installed-commit`, and `update.sh` rebuilds when that is behind
HEAD even with nothing to pull.

**Verified here:** 49 tests, clippy `-D warnings` across the workspace
*including* `lantern-gtk` (compiled on this Mac against Homebrew GTK 4.24,
using only the `v4_10` API), the GTK app starts clean, the Swift app compiles
warning-free and its engine discovered a loopback peer. **Not verified:** the
SwiftUI and GTK windows were not looked at on screen, and the cross-machine
Wi-Fi behaviour needs the Linux box on this build — run `lantern-doctor` on
both and record it here.

## 9 Nov 2026 — "the other Mac is there but messages don't send"; Linux opened in a browser

**macOS: the Local Network switch was On, but not for the app that ran.**
macOS treats an app without a decision as no for traffic it **starts**, but
lets it **answer**: beacons came in, replies to them went out (including the
new unicast copies, which is why a fresh peer's reply worked and the same
send 37 s later didn't), inbound sessions from Linux delivered fine, and
every outbound QUIC dial failed in quinn-udp with EHOSTUNREACH. Seen, never
sent.

The cause took two passes to find. `com.apple.networkextension.plist` holds
**one `networkprivacy-<GeneratedUID>` configuration per user**, and this Mac
has a stale one from a user that no longer exists. The first read hit that one
(`DenyMulticast = true`, `MulticastPreferenceSet = false`) and wrongly
concluded "never decided". Match the suffix to
`dscl . -read /Users/$USER GeneratedUID`. The real user's rule for
`local.lantern.gui` was **allowed** and had been since 7 Nov. But the rules
match on `SigningIdentifier` (no designated requirement), and install.sh only
ever ran swiftc, whose linker signature names the code `Lantern`. No rule
matched `Lantern`, so it was undecided-hence-denied. And macOS never
prompted, presumably because it had already recorded an answer for the
bundle id. Re-signing the installed bundle (`codesign --force --sign -`) and
relaunching it delivered all 11 queued messages within two seconds, with no
prompt and no change to any setting. install.sh and make-dmg.sh now sign
(invariant 9). The DMG's main executable is a bash bootstrap that execs
`LanternShell`, so `LanternShell` gets the identifier too. Check it with
`codesign -dv /Applications/Lantern.app` → `Identifier=local.lantern.gui`.

Kept from the first pass: the app runs `LocalNetworkCheck` at launch, a
Bonjour browse for a throwaway service it also advertises. On a first install
that is what makes macOS show the prompt, and its
`kDNSServiceErr_PolicyDenied` is the reliable read-back. Denied → the banner
(overriding the engine's link status, which looked healthy). Allowed →
`/api/refresh`, so the queue flushes now. `NSBonjourServices` added. The engine
inherits the app's responsibility (it's spawned by it), so only the app needs
the identifier. The engine binary keeps its linker signature.

**Not detected by the 31 Oct link check**, and that's worth knowing: it calls
the link blocked only when *every* LAN send fails, and here the directed
broadcast and the reply-unicasts succeed. The engine alone cannot see this
state; only the app can ask macOS.

**Linux: Ubuntu 24.04 → 26.04 removed `libgtk-4-dev`.** The update's
install.sh found no GTK 4.10 dev files, took the fresh-install fallback and
rewrote the launcher to the browser version — while the update relaunched the
*old* (3 Sep) `lantern-gtk`, so two engines ran on one profile. install.sh now
exits 3 before replacing anything when a native app is installed but can't be
rebuilt, and update.sh turns that into "run `sudo apt install libgtk-4-dev`".

**One engine per profile** (`lantern_core::lock_profile`, `engine.lock` in the
data dir, `File::try_lock`, held for the process's life, names the holder in
the error). Two engines on one profile announce one identity with two QUIC
ports, so peers deliver to whichever they heard last. lantern-gui, the CLI
and the GTK app take it before `Core::start`; GTK checks it before starting a
core at all and shows "already running" if another engine holds it, while a
second GTK launch still just focuses the window. Tests don't take it — they
restart cores in-process.

**Queued-message retries run off the discovery loop.** `flush_undelivered`
was awaited inline; a dial to an unreachable peer takes the handshake
timeout (8 s), stalling every other beacon behind it. Now spawned, one per
peer at a time, and a failure is logged (once per peer per 10 min) instead
of swallowed.

### Later on 9 Nov — the newest message hid behind the composer (0.2.4)

**macOS, three causes, each found with a scripted build** (below):

- **LazyVStack estimates the scroll height.** For rows it hasn't built,
  SwiftUI guesses, and with chat bubbles of every height it guessed short.
  The NSScrollView's document ended up to 120pt above the real last
  message, so no scroll, SwiftUI's or AppKit's, could bring it into view.
  The newest `eagerTail` (50) messages are now a plain VStack below the lazy
  history. All 500 eager took 1.5 s to open and 0.3 s per send. The split
  opens in ~0.2 s and sends in under 0.1 s.
- **A GeometryReader isn't re-measured on a plain scroll** (macOS 27,
  NSScrollView-backed ScrollView). A marker's preference updates when
  content changes, never when the person scrolls. A preference set in a
  ScrollView's `.background` never arrives at all. So "at the bottom?" can't
  come from SwiftUI. `ScrollWatcher` is an NSView in the end marker's
  background that observes the clip view's bounds/frame and the document's
  frame. It reads the scroll position from AppKit. It counts a scroll only
  when the position moves while the visible and content heights hold;
  otherwise the composer shrinking reads as "scrolled away". While
  following, it re-pins on any size change.
- **onChange runs after layout.** By the time `onChange(of: items)` or a
  composer height change fires, the new row is already laid out. So "is
  the end on screen?" asked then says no. Following is decided only by
  scrolls, never by growth.

Incoming while scrolled up shows a "N new messages" pill. Your own sends
always scroll.

**Linux:** the four-frame tick pin is replaced by a `stick` flag fed by
`value-changed`. `notify::upper` and `notify::page-size` re-pin from an idle
while it's set.

**How it was tested, without screen access:** a scratch copy of
Lantern.swift with test hooks (`LANTERN_TEST_LOG`) opened the first peer
and sent 12 messages through `sendMessage()`. It grew the composer with a
5-line draft, scrolled up, and logged AppKit's distance-from-end after each
step. Incoming messages came from a second engine over loopback only:
`lantern-gui --data-dir <scratch> --discovery-port 3941 --targets 3940,3941
--gui-port 4001 --broadcast=false`, with the app on `LANTERN_PORT=3940
LANTERN_BROADCAST=false`. Nothing reaches the LAN or the real instance on
3939. The GTK app got the same script, using `entry.emit_activate()`.

**Sidebar:** names are 14pt semibold on macOS, 1.12em on Linux. Avatars are
38.

## Open defects

1. **Wordlist is still a procedural CVCV placeholder** (DESIGN §3.2 wants a
   natural-language phonetic wordlist screened for near-homophones before
   widespread use). The 80-bit extraction and half-overlap bugs are now fixed
   in `lantern-crypto`: `safety_words` reads 8 contiguous 10-bit slices from
   `fp[..10]` (zero discarded bits across 2 × 1024 halves), and the two halves
   use disjoint initial consonants (`b/d/f/g/k/l/m/n` vs `p/r/s/t/v/w/y/z`).
   *(Note: changing `safety_words` changes displayed words relative to 0.2.4.)*
2. **Discovery cannot cross a subnet.** Broadcast only; mDNS-SD and anchors
   unimplemented. Two VLANs will never see each other.
3. **No IPv6 discovery** — the RFC 3306 group from §2.2 is designed, absent.
4. **Pending shell parity screens (DESIGN §5.3):** Transfer Center, Log
   Viewer, Command Palette, Screenshot Annotator, and `group` settings UI are
   still unbuilt across shells; `lantern-ipmsg` (Phase 7) is unbuilt.

## Conventions (non-negotiable)

- **Commits:** author is Utsav Vaghasiya <admin@upplus.com.au>. **No
  co-author trailers of any kind** — owner's explicit requirement.
- **Quality bar:** `cargo test` green and `cargo clippy` clean before any
  commit. Parsers never panic on hostile input.
- **Honesty in UX copy:** plain language, limits stated (see brand guide §06).
- **Brand:** icon/wordmark rules in the brand guide are binding. Laltain
  green is reserved for the mark. Product UI uses platform-native type.

## Build & test quickstart

```
cargo test                        # 21 tests
cargo build --release             # engine + CLI + web GUI
bash install.sh                   # platform install (mac: SwiftUI app too)
lantern-doctor                    # diagnose "nobody shows up" — run on BOTH
# two instances on one machine:
lantern-gui --targets 3939,3940
lantern-gui --name Second --data-dir ~/.lantern2 \
    --discovery-port 3940 --targets 3939,3940 --gui-port 4000

# same, for the GTK app — it reads env vars, not flags. LANTERN_DATA_DIR is
# what allows the second process to exist at all (see the Linux shell notes).
LANTERN_NAME=A LANTERN_TARGETS=3939,3940 lantern-gtk &
LANTERN_NAME=B LANTERN_DATA_DIR=~/.lantern2 LANTERN_PORT=3940 \
    LANTERN_TARGETS=3939,3940 lantern-gtk &
```

Every beacon target is a **port**, and a node only learns about peers whose
beacons reach the port it listens on. A third instance on 3941 stays
invisible until the others list 3941 in `--targets`/`LANTERN_TARGETS` too.

## Environment gotchas (learned the hard way)

- **Some sandboxed environments cannot push to this repo** — their git/API
  proxy is bound to a configured repo set and returns 403 regardless of
  credentials. Flow: commit there → `git bundle` → a machine that can push.
- **Desktop-bridge VM** (device_bash) has git but **no network**; `git`
  operations directly on mounted folders hit lock errors (clone in VM $HOME,
  `cp -a` to the mount); `rm` is not permitted on mounts (use `mv` to a
  `_to_delete/` folder).
- Ubuntu 22.04 ships GTK 4.6 — too old for `lantern-gtk` (needs 4.10+);
  install.sh detects and falls back gracefully.
- **SwiftUI: `.fixedSize(horizontal: false, vertical: true)` on a `Text` in
  the `NavigationSplitView` *detail* pane silently blanks the whole
  **sidebar** column** — no crash, no log, the data is fine and the detail
  pane still draws. Cost hours on 17 Aug 2026. Give such text a width
  (`.frame(maxWidth: .infinity, alignment: .leading)`) or a `lineLimit`
  instead. If a pane ever renders empty, bisect the *other* pane.
- `cargo test` at the workspace root fails on macOS because `lantern-gtk`
  needs pkg-config/GTK. Use `cargo test --workspace --exclude lantern-gtk`.
- **macOS 27 SDK + Command Line Tools only = SwiftUI won't compile** (9 Nov
  2026). In that SDK `@State` is a macro whose plugin (`libSwiftUIMacros`)
  ships only in Xcode's `MacOSX.platform`, so every `@State` fails with
  "plugin for module 'SwiftUIMacros' not found" and install.sh died at
  Step 5 on the second Mac. It works on Utsav's Mac only because
  xcode-select points at Xcode. The Tools also ship the previous SDK
  (`MacOSX26.5.sdk`), and install.sh now retries against it when it sees
  that error. Reproduce with
  `DEVELOPER_DIR=/Library/Developer/CommandLineTools swiftc …`. Building
  against the Xcode toolchain alone hides it.

## Audit & hardening pass (uncompiled in snap sandbox)

An end-to-end audit across crates, shells, and packaging landed the following
changes in the working tree (run `cargo test --workspace` and `cargo clippy
--workspace --all-targets -- -D warnings` on a host with Cargo before
committing, plus `swiftc` on macOS):

- **Beacon parser (`lantern-proto`):** reject trailing CBOR payload bytes,
  duplicate CBOR map keys, and out-of-range integer values (`port`, `caps`)
  instead of truncating with `as`.
- **Safety words (`lantern-crypto`):** fixed `fp[..10]` contiguous 80-bit
  extraction (no discarded bits) and made even/odd halves consonant-disjoint.
- **Transport (`lantern-transport`, `lantern-core`):** added
  `Transport::accept_incoming()` so `spawn_accept_loop` completes QUIC/TLS
  handshakes per spawned task instead of letting one stalled peer block accepts;
  guarded session cleanup with `same_channel` so an old closing stream cannot
  evict a newer session for the same peer.
- **File integrity & bounds (`lantern-core`):** rejected `OfferFile` with
  `chunk_size > CHUNK_SIZE`, guarded stream reads against buffer overflow,
  verified assembled file size and whole-file BLAKE3 root in
  `PartialState::finalize` before moving to `Downloads`, deduplicated
  `AcceptFile.need` indices with exact `already` byte math, fixed
  `reply_to_offer` dropping `pending_offers` before finalize error recovery,
  and tightened `sanitize_filename` against control and Windows-illegal chars.
- **Offline sealed queue & replies (`lantern-store`, `lantern-core`,
  `lantern-gui`):** preserved `sealed` across queued offline messages while
  limiting `Store::open_message` to `outgoing = 0`; added `send_sealed_reply`
  so sealed replies preserve `reply_to`.
- **Shells (`linux-native`, `lantern-cli`, `lantern-gui`, `Lantern.swift`):**
  fixed GTK `"Your safety words"` tooltip using `fingerprint_words()` (it was
  hashing raw pubkey bytes instead of the BLAKE3 digest!), fixed GTK empty
  search state resetting to peer roster, added `/open` and `/presence` to CLI,
  added search bar, reply quotes, presence selector, delete, and XSS-safe
  `initials()` escaping in web `index.html`, and allowed macOS text queueing to
  offline peers plus `"Opened"` seal receipts.
- **Responsive UX & WhatsApp-Mac feel (`lantern-core`, `update`, `lantern-gui`,
  `Lantern.swift`, `linux-native`, `packaging/update.sh`):**
  - `Core::send_inner` fast-paths warm sessions and moves cold QUIC dials +
    flush loops to the background so sending never stalls UIs for the 8s
    handshake timeout.
  - `update::start` drops its redundant pre-handoff `git fetch`,
    `/api/update/apply` runs `spawn_blocking`, `update.sh --handoff` checks both
    `lantern-gui` and `lantern-gtk` up to 5s, and GTK closes cleanly 1s after
    starting the updater (mirroring macOS).
  - macOS (`Lantern.swift`): cached `DateFormatter`s (`DateFormats`), O(1)
    `itemsById` quote map, per-peer `historyCache` (0ms chat switching with
    no empty flash), optimistic 0ms send, sidebar `lastPreviews` + timestamps,
    unified contact+message search, unchanged-roster diff skip, removed 300ms
    non-animated scroll delay, and WhatsApp-style `✓` / `✓✓` checkmarks.
  - Linux (`linux-native`): fixed `MessageDelivered` / `MessageOpened` forever
    leaving ticks at `◷`, added `early_acks`, async history/search/delete/clear/update
    off the GTK main thread, 140ms search debounce + contact search, `last_roster_sig`
    rebuild skip, coalesced idle auto-scroll, WhatsApp-style 5-minute run grouping,
    reply quotes (`msg.reply` + Esc strip), DND header toggle, and offline notice bar.
- **Windows CI package note (resolved):** `.github/workflows/ci.yml` already
  runs `bash packaging/make-windows.sh` and uploads `dist/lantern-windows-x64.zip`.
- **Update relaunch & macOS sheet quit fixes:**
  - **Linux (`update.rs`, `packaging/update.sh`, `linux-native`):** autostarted
    `lantern-gtk` carries `LANTERN_START_HIDDEN=1`, which was inherited across
    `update::start` → `update.sh --handoff` → `relaunch()`, causing the newly
    updated app to start silently without presenting its window. Removed
    `LANTERN_START_HIDDEN` in both `update::start` (`.env_remove`) and
    `relaunch()` (`unset`), redirected `relaunch` stdio (`</dev/null`), and
    tightened `linux-native` to hide only when `LANTERN_START_HIDDEN` is `"1"`
    or `"true"`.
  - **macOS (`Lantern.swift`, `packaging/update.sh`, `install.sh`):**
    `applyUpdate()` disabled `Close` and called `NSApp.terminate(nil)` while the
    SwiftUI `.sheet` was still presented (AppKit can refuse termination on an
    attached modal sheet), and `update.sh --handoff` only killed `lantern-gui`,
    leaving `Lantern.app` stuck open on the popup. Now `quitForUpdater()`
    dismisses `showUpdates`, calls `window.endSheet`, terminates child `engine`,
    calls `NSApp.terminate(nil)` with a `0.8s` `exit(0)` fallback; `UpdateSheet`
    shows `"Starting updater…"` and inline errors (`updateError`) and never
    disables `"Close"`; `update.sh` waits for / terminates
    `Lantern.app/Contents/MacOS/Lantern`, includes `/opt/homebrew/bin` +
    `~/.cargo/bin` in `PATH` for GUI-launched builds, and records `say ok done`
    before `relaunch` so the restarted app sees `"ok"`.
- **iMessage-like animations, macOS scroll fix, and Linux bubble clarity:**
  - **macOS (`Lantern.swift`):** fixed `ScrollWatcher` snapping the viewport
    back to the bottom whenever `LazyVStack` adjusted estimated content height
    within 60pt (`liveScrolling` tracking via `willStartLiveScrollNotification` /
    `didEndLiveScrollNotification`, 16pt/4pt thresholds, never fighting user
    scroll). Added calm iMessage-like entrance glide (`0.56s` cubic-bezier
    fade + scale + slide-up via `animateIn`, preserved across `local-` → UUID
    reconciliation with `ChatItem.viewID`) synced with smooth `NSAnimationContext`
    scrolling (`scrollToEnd(animated:)`), leaving history opens at 0ms.
  - **Linux (`apps/linux-native/src/main.rs`):** separated sender vs receiver
    visually with `@theme_selected_bg_color` / `@theme_selected_fg_color`
    right-aligned accent bubbles (`16px 16px 4px 16px`, contrasted selection) vs
    elevated card incoming bubbles (`16px 16px 16px 4px` with peer avatar +
    turn caption), 72px opposite-side gutters so long messages never span across
    the pane, timestamps/ticks tucked below bubbles, direct row weak-ref deletion,
    and 500ms `gtk::Revealer` (`SlideUp`) + CSS fade entrance animations for
    live sends/receives while history switches stay 0ms.
