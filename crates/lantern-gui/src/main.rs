//! Lantern GUI: the full engine with a local graphical interface.
//!
//! Serves on 127.0.0.1 ONLY — the interface is reachable from this machine
//! and nowhere else. All peer traffic is the same QUIC/TLS protocol the CLI
//! speaks; the browser is just the window glass.
//!
//! This is the interim GUI. The native SwiftUI / GTK4 shells from the
//! design doc replace it; the HTTP API here deliberately mirrors the core
//! API those shells will consume via FFI.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    extract::{ws::WebSocketUpgrade, DefaultBodyLimit, Path as AxPath, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::{delete, get, post},
    Json, Router,
};
use clap::Parser;
use lantern_core::{Core, CoreConfig, CoreEvent};
use serde::Deserialize;
use uuid::Uuid;
use serde_json::json;
use tokio::sync::broadcast;

#[derive(Parser, Debug)]
#[command(name = "lantern-gui", about = "Lantern — serverless LAN messenger (GUI)")]
struct Args {
    #[arg(long, default_value = "")]
    name: String,
    #[arg(long, default_value = "~/.lantern")]
    data_dir: String,
    #[arg(long, default_value_t = 3939)]
    discovery_port: u16,
    /// Comma-separated beacon target ports (same-host testing).
    #[arg(long, default_value = "3939")]
    targets: String,
    /// Real-LAN mode: subnet broadcast on. Pass --broadcast=false for
    /// same-machine testing.
    #[arg(long, action = clap::ArgAction::Set, default_value_t = true)]
    broadcast: bool,
    /// Group label announced in beacons (like ipmsg's group). Empty = none.
    #[arg(long, default_value = "")]
    group: String,
    /// Localhost port for the interface.
    #[arg(long, default_value_t = 3999)]
    gui_port: u16,
}

struct App {
    core: Arc<Core>,
    events: broadcast::Sender<String>,
    name: String,
    upload_dir: PathBuf,
}

fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let args = Args::parse();

    let name = if args.name.is_empty() {
        std::env::var("USER").unwrap_or_else(|_| "me".into())
    } else {
        args.name.clone()
    };
    let data_dir = expand_tilde(&args.data_dir);
    let targets: Vec<u16> = args
        .targets
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();

    // Claim the interface port before starting the engine. The macOS app
    // launches an engine every time it opens, and the extra one used to get
    // as far as beaconing — announcing a brand-new QUIC port — before failing
    // here and exiting. Every peer then dialled that dead port until the
    // real engine's next heartbeat corrected it: messages timing out for
    // most of a minute, for no visible reason. Now a duplicate stops before
    // it touches the network.
    let addr: SocketAddr = ([127, 0, 0, 1], args.gui_port).into();
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "Lantern engine already running on localhost:{} ({e}) — leaving it be.",
                args.gui_port
            );
            std::process::exit(0);
        }
    };

    // And the profile, which the port alone doesn't protect: the GTK app
    // and the CLI run engines too, without this port. Two engines on one
    // profile announce one identity twice and peers deliver to whichever
    // they heard last — see `lock_profile`.
    let _profile = match lantern_core::lock_profile(&data_dir) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let (core, mut events_rx) = Core::start(CoreConfig {
        data_dir: data_dir.clone(),
        display_name: name.clone(),
        discovery_port: args.discovery_port,
        beacon_targets: targets,
        broadcast: args.broadcast,
        group: args.group.clone(),
        quic_port: 0,
        in_memory_store: false,
        // The web UI can consent now, so gate strangers' big files.
        auto_accept_limit: Some(25 * 1024 * 1024),
        download_dir: lantern_core::user_download_dir(),
    })
    .await?;
    core.announce().await;

    let (events_tx, _) = broadcast::channel::<String>(256);
    let app = Arc::new(App {
        core: core.clone(),
        events: events_tx.clone(),
        name: name.clone(),
        upload_dir: data_dir.join("outbox"),
    });

    // Pump core events → JSON → every connected browser.
    tokio::spawn(async move {
        while let Some(ev) = events_rx.recv().await {
            let msg = event_json(&ev);
            let _ = events_tx.send(msg.to_string());
        }
    });

    let router = Router::new()
        .route("/", get(index))
        .route("/api/me", get(me))
        .route("/api/peers", get(peers))
        .route("/api/history/{id}", get(history).delete(clear_history))
        .route("/api/message/{mid}", delete(delete_message))
        .route("/api/msg", post(send_msg))
        // Axum caps request bodies at 2 MB by default, which quietly turned
        // every browser file send over that size into a 413 — a file-transfer
        // app that can't send a 3 MB photo from its own window. The body is
        // buffered in memory here, so the cap is raised rather than removed;
        // the native shells avoid the copy entirely via /api/filepath.
        .route(
            "/api/file",
            post(send_file).layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route("/api/filepath", post(send_filepath))
        .route("/api/trust", post(trust))
        // Break a seal: reveals locally and tells the sender it was opened.
        .route("/api/open/{mid}", post(open_message))
        // Consent answers for a held offer (file-offer-pending).
        .route("/api/xfer/{xid}/accept", post(xfer_accept))
        .route("/api/xfer/{xid}/decline", post(xfer_decline))
        .route("/api/search", get(search))
        .route("/api/mark-read/{id}", post(mark_read))
        .route("/api/unread", get(unread))
        .route("/api/presence", post(presence))
        .route("/api/refresh", post(refresh))
        .route("/api/link", get(link))
        .route("/api/version", get(version))
        // A check fetches from GitHub — a side effect, so it's a POST.
        .route("/api/update/check", post(update_check))
        .route("/api/update/apply", post(update_apply))
        .route("/api/update/state", get(update_state))
        .route("/ws", get(ws_upgrade))
        .with_state(app);

    println!("Lantern GUI → http://localhost:{}", args.gui_port);
    println!("identity: {}", Core::words_for(&core.identity_id()).join(" · "));
    axum::serve(listener, router).await?;
    Ok(())
}

fn event_json(ev: &CoreEvent) -> serde_json::Value {
    match ev {
        CoreEvent::PeerSeen { id, name, host, addr, new, state, status, group } => json!({
            "type": "peer", "id": hex::encode(id), "name": name,
            "host": host, "addr": addr.to_string(), "new": new,
            "state": *state as u8, "status": status, "group": group
        }),
        CoreEvent::SessionEstablished { id } => {
            json!({ "type": "session", "id": hex::encode(id) })
        }
        CoreEvent::MessageReceived { peer, peer_name, mid, text, ts, reply_to, sealed } => json!({
            "type": "msg", "peer": hex::encode(peer), "peer_name": peer_name,
            "mid": mid.to_string(), "text": text, "ts": ts,
            "reply_to": reply_to.map(|r| r.to_string()), "sealed": sealed
        }),
        CoreEvent::MessageDelivered { mid } => {
            json!({ "type": "delivered", "mid": mid.to_string() })
        }
        CoreEvent::MessageOpened { mid } => {
            json!({ "type": "opened", "mid": mid.to_string() })
        }
        CoreEvent::TrustWarning { id, detail } => json!({
            "type": "trust-warning", "id": hex::encode(id), "detail": detail
        }),
        CoreEvent::FileOfferPending { peer, peer_name, xid, name, size } => json!({
            "type": "file-offer-pending", "peer": hex::encode(peer),
            "peer_name": peer_name, "xid": xid.to_string(),
            "name": name, "size": size
        }),
        CoreEvent::FileOffered { peer, peer_name, xid, name, size } => json!({
            "type": "file-offered", "peer": hex::encode(peer), "peer_name": peer_name,
            "xid": xid.to_string(), "name": name, "size": size
        }),
        CoreEvent::FileReceived { peer, xid, name, path, size } => json!({
            "type": "file-received", "peer": hex::encode(peer),
            "xid": xid.to_string(), "name": name,
            "path": path.display().to_string(), "size": size
        }),
        CoreEvent::FileSent { xid, ok, err } => json!({
            "type": "file-sent", "xid": xid.to_string(), "ok": ok, "err": err
        }),
        CoreEvent::ChunksSent { xid, sent, total } => json!({
            "type": "chunks-sent", "xid": xid.to_string(), "sent": sent, "total": total
        }),
        CoreEvent::TransferProgress { xid, outgoing, bytes, total, bps, eta_s } => json!({
            "type": "progress", "xid": xid.to_string(), "outgoing": outgoing,
            "bytes": bytes, "total": total, "bps": bps, "eta_s": eta_s
        }),
        CoreEvent::LinkChanged { status, detail } => link_json(*status, detail.as_deref()),
    }
}

/// `{"type":"link","status":"ok"|"no-network"|"blocked","detail":…}` — the
/// same shape for the live event and for `GET /api/link`, so a shell that
/// connects late reads the state it missed the event for.
fn link_json(status: lantern_core::LinkStatus, detail: Option<&str>) -> serde_json::Value {
    json!({
        "type": "link",
        "status": match status {
            lantern_core::LinkStatus::Ok => "ok",
            lantern_core::LinkStatus::NoNetwork => "no-network",
            lantern_core::LinkStatus::Blocked => "blocked",
        },
        "detail": detail,
    })
}

async fn link(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let (status, detail) = app.core.link_status();
    Json(link_json(status, detail.as_deref()))
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../assets/index.html"))
}

async fn me(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let id = app.core.identity_id();
    Json(json!({
        "name": app.name,
        "id": hex::encode(id),
        "short": hex::encode(&id[..6]),
        "words": Core::words_for(&id),
        "quic_port": app.core.quic_port(),
    }))
}

async fn peers(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let peers = app.core.peers().await;
    let list: Vec<_> = peers
        .into_iter()
        .map(|p| {
            json!({
                "id": hex::encode(p.id),
                "name": p.name,
                "host": p.host,
                "addr": p.quic_addr.to_string(),
                "verified": app.core.is_verified(&p.id),
                "words": Core::words_for(&p.id),
                "online": p.online,
                "state": match p.state {
                    lantern_core::Presence::Away => "away",
                    lantern_core::Presence::Dnd => "dnd",
                    _ => "active",
                },
                "status": p.status,
                "group": p.group,
                "since_beacon_s": p.since_beacon.map(|d| d.as_secs()),
            })
        })
        .collect();
    Json(json!(list))
}

fn parse_id(hexid: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hexid).ok()?;
    bytes.try_into().ok()
}

async fn history(
    State(app): State<Arc<App>>,
    AxPath(id): AxPath<String>,
) -> impl IntoResponse {
    let Some(pid) = parse_id(&id) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad id"}))).into_response();
    };
    let msgs: Vec<_> = app
        .core
        .history(&pid, 500)
        .into_iter()
        .map(|m| {
            json!({
                "mid": m.mid.to_string(),
                "outgoing": m.outgoing,
                "ts": m.ts,
                "text": m.text,
                "state": m.state,
                "reply_to": m.reply_to.map(|r| r.to_string()),
                "sealed": m.sealed,
            })
        })
        .collect();
    Json(json!(msgs)).into_response()
}

/// Delete this machine's copy of a whole conversation. Nothing is sent to the
/// peer — their history is theirs — so the response reports only what went
/// from here, and the shell's wording has to match that.
async fn clear_history(
    State(app): State<Arc<App>>,
    AxPath(id): AxPath<String>,
) -> impl IntoResponse {
    let Some(pid) = parse_id(&id) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad id"}))).into_response();
    };
    Json(json!({"deleted": app.core.clear_history(&pid)})).into_response()
}

/// Delete one message from this machine's copy of the history.
async fn delete_message(
    State(app): State<Arc<App>>,
    AxPath(mid): AxPath<String>,
) -> impl IntoResponse {
    let Ok(mid) = Uuid::parse_str(&mid) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad mid"}))).into_response();
    };
    Json(json!({"deleted": app.core.delete_message(&mid)})).into_response()
}

async fn open_message(
    State(app): State<Arc<App>>,
    AxPath(mid): AxPath<String>,
) -> impl IntoResponse {
    let Ok(mid) = Uuid::parse_str(&mid) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad mid"}))).into_response();
    };
    app.core.open_message(mid).await;
    Json(json!({"ok": true})).into_response()
}

async fn xfer_accept(
    State(app): State<Arc<App>>,
    AxPath(xid): AxPath<String>,
) -> impl IntoResponse {
    let Ok(xid) = Uuid::parse_str(&xid) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad xid"}))).into_response();
    };
    match app.core.accept_file(xid).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => (
            StatusCode::GONE,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn xfer_decline(
    State(app): State<Arc<App>>,
    AxPath(xid): AxPath<String>,
) -> impl IntoResponse {
    let Ok(xid) = Uuid::parse_str(&xid) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad xid"}))).into_response();
    };
    app.core.decline_file(xid).await;
    Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct SearchParams {
    q: String,
}

async fn search(
    State(app): State<Arc<App>>,
    Query(p): Query<SearchParams>,
) -> Json<serde_json::Value> {
    let hits: Vec<_> = app
        .core
        .search(&p.q, 50)
        .into_iter()
        .map(|m| {
            json!({
                "mid": m.mid.to_string(),
                "peer": hex::encode(m.peer_id),
                "outgoing": m.outgoing,
                "ts": m.ts,
                // A sealed hit is shown as found, not read out. The words
                // are withheld here rather than trusted to every shell.
                "text": if m.sealed && !m.outgoing { String::new() } else { m.text },
                "sealed": m.sealed,
            })
        })
        .collect();
    Json(json!(hits))
}

async fn mark_read(
    State(app): State<Arc<App>>,
    AxPath(id): AxPath<String>,
) -> impl IntoResponse {
    let Some(pid) = parse_id(&id) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad id"}))).into_response();
    };
    Json(json!({"read": app.core.mark_read(&pid)})).into_response()
}

async fn unread(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let list: Vec<_> = app
        .core
        .unread_counts()
        .into_iter()
        .map(|(id, n)| json!({"peer": hex::encode(id), "n": n}))
        .collect();
    Json(json!(list))
}

#[derive(Deserialize)]
struct PresenceReq {
    #[serde(default)]
    away: bool,
    /// "active" | "away" | "dnd". Wins over `away`, which older shells send.
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    status: String,
}

async fn presence(
    State(app): State<Arc<App>>,
    Json(req): Json<PresenceReq>,
) -> Json<serde_json::Value> {
    let state = match req.state.as_deref() {
        Some("dnd") => lantern_core::Presence::Dnd,
        Some("away") => lantern_core::Presence::Away,
        Some(_) => lantern_core::Presence::Active,
        None if req.away => lantern_core::Presence::Away,
        None => lantern_core::Presence::Active,
    };
    app.core.set_presence(state, &req.status).await;
    Json(json!({"ok": true}))
}

#[derive(Deserialize)]
struct MsgReq {
    peer: String,
    text: String,
    /// Optional mid this message answers.
    #[serde(default)]
    reply_to: Option<String>,
    /// Deliver sealed: the receiver sees an envelope until they open it.
    #[serde(default)]
    sealed: bool,
}

async fn send_msg(
    State(app): State<Arc<App>>,
    Json(req): Json<MsgReq>,
) -> impl IntoResponse {
    let Some(pid) = parse_id(&req.peer) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad id"}))).into_response();
    };
    // An unparseable reply_to is dropped rather than rejected: the message
    // itself is still worth sending.
    let reply_to = req.reply_to.as_deref().and_then(|r| Uuid::parse_str(r).ok());
    let sent = if req.sealed {
        app.core.send_sealed_reply(pid, &req.text, reply_to).await
    } else {
        app.core.send_reply(pid, &req.text, reply_to).await
    };
    match sent {
        Ok(mid) => Json(json!({"mid": mid.to_string()})).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct FileParams {
    peer: String,
    name: String,
}

async fn send_file(
    State(app): State<Arc<App>>,
    Query(params): Query<FileParams>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let Some(pid) = parse_id(&params.peer) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad id"}))).into_response();
    };
    // The browser hands us bytes; the core API wants a path. Stage into the
    // outbox dir under a sanitized name, then hand off.
    let safe: String = params
        .name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .chars()
        .filter(|c| !matches!(c, ':' | '\0'))
        .collect();
    let safe = if safe.is_empty() || safe.starts_with('.') {
        format!("upload-{}", uuid::Uuid::new_v4())
    } else {
        safe
    };
    if let Err(e) = tokio::fs::create_dir_all(&app.upload_dir).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response();
    }
    let path = app.upload_dir.join(&safe);
    if let Err(e) = tokio::fs::write(&path, &body).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response();
    }
    match app.core.send_file(pid, &path).await {
        Ok(xid) => Json(json!({"xid": xid.to_string(), "name": safe})).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct FilePathReq {
    peer: String,
    path: String,
}

/// Send a file the native shell already has a real path for. The server
/// binds to 127.0.0.1 only, so callers are by definition local — same
/// user, same machine — and may reference any path they can read anyway.
async fn send_filepath(
    State(app): State<Arc<App>>,
    Json(req): Json<FilePathReq>,
) -> impl IntoResponse {
    let Some(pid) = parse_id(&req.peer) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad id"}))).into_response();
    };
    let path = std::path::PathBuf::from(&req.path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    match app.core.send_file(pid, &path).await {
        Ok(xid) => Json(json!({"xid": xid.to_string(), "name": name})).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct TrustReq {
    peer: String,
}

async fn trust(
    State(app): State<Arc<App>>,
    Json(req): Json<TrustReq>,
) -> impl IntoResponse {
    let Some(pid) = parse_id(&req.peer) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "bad id"}))).into_response();
    };
    app.core.set_verified(&pid, true);
    Json(json!({"ok": true})).into_response()
}

/// Ask everyone on the link to check in, then answer with the roster.
///
/// Discovery is already automatic — beacons go out on a heartbeat and peers
/// appear on their own. This is for the moment when someone has just started
/// Lantern on the other machine, or the network moved underneath (VPN up,
/// Wi-Fi switched), and waiting out a heartbeat feels like being stuck.
///
/// `refresh` sends a Ping, not a Hello: a peer only answers a beacon from an
/// identity that is new to it, so re-announcing at a node that already knows
/// us gets nothing back. Ping is the "everyone speak up".
async fn refresh(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    app.core.refresh().await;
    // A beacon is UDP: the replies land in the next few hundred milliseconds,
    // not instantly. Wait briefly so the roster in this reply is the refreshed
    // one — otherwise the button looks like it did nothing.
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let peers = app.core.peers().await;
    Json(json!({
        "asked": true,
        "peers": peers.len(),
        "online": peers.iter().filter(|p| p.online).count(),
    }))
}

/// What this copy was built from, plus how the last update went. Cheap and
/// side-effect free — the shells show it in an About/Updates panel.
async fn version(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let b = lantern_core::update::BuildInfo::current();
    Json(json!({
        "commit": b.commit,
        "date": b.date,
        "repo": b.repo.map(|p| p.display().to_string()),
        "last_update": app.core.last_update_state().map(state_json),
    }))
}

fn state_json(s: lantern_core::update::UpdateState) -> serde_json::Value {
    json!({
        "state": s.state, "step": s.step, "message": s.message,
        "commit": s.commit, "started": s.started,
    })
}

async fn update_check(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let c = app.core.check_update().await;
    Json(json!({
        "commit": c.build.commit,
        "date": c.build.date,
        "branch": c.branch,
        "behind": c.behind,
        "commits": c.commits,
        "dirty": c.dirty,
        "blocked": c.blocked,
        "can_update": c.can_update(),
        "summary": c.summary(),
    }))
}

/// Start the update. The engine is about to be replaced and restarted by the
/// script it spawns, so the answer says what will happen rather than what
/// happened — nothing here can report the outcome, and pretending it could
/// would be the lie. Shells read `/api/update/state` (or the state file)
/// afterwards.
async fn update_apply(State(app): State<Arc<App>>) -> impl IntoResponse {
    let core = app.core.clone();
    let res = tokio::task::spawn_blocking(move || core.start_update())
        .await
        .unwrap_or_else(|_| Err("The updater crashed while starting.".into()));
    match res {
        Ok(()) => Json(json!({
            "started": true,
            "note": "Lantern will close, rebuild itself, and reopen. \
                     Progress is in ~/.lantern/update.log."
        }))
        .into_response(),
        Err(reason) => (
            StatusCode::CONFLICT,
            Json(json!({"started": false, "error": reason})),
        )
            .into_response(),
    }
}

async fn update_state(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    Json(match app.core.last_update_state() {
        Some(s) => state_json(s),
        None => json!(null),
    })
}

async fn ws_upgrade(
    State(app): State<Arc<App>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |mut socket| async move {
        let mut rx = app.events.subscribe();
        loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Ok(msg) => {
                        if socket
                            .send(axum::extract::ws::Message::Text(msg.into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                },
                incoming = socket.recv() => match incoming {
                    Some(Ok(_)) => continue, // pings etc.
                    _ => break,
                },
            }
        }
    })
}
