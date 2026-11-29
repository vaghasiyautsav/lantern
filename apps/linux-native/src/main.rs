//! Lantern — native Linux app (GTK4). No web view.
//!
//! Unlike the interim served GUI, this links `lantern-core` directly —
//! the design doc's Phase 5 architecture. The core runs on a Tokio
//! runtime in a background thread; events cross into GTK's main context
//! over an async channel; commands go the other way via runtime handle.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gtk4 as gtk;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use lantern_core::{Core, CoreConfig, CoreEvent};

/// Also the Wayland `app_id`. GNOME matches a window to its launcher by
/// looking for `<app_id>.desktop`, and uses that file's `Icon=` for the dock.
/// If this constant and the installed .desktop filename ever disagree, the
/// app runs with a generic fallback icon — see `install.sh`.
const APP_ID: &str = "local.lantern.gtk";

struct Backend {
    core: Arc<Core>,
    rt: tokio::runtime::Handle,
    /// Shown as the sender on our own messages.
    my_name: String,
    /// Where the updater writes its state and log.
    data_dir: std::path::PathBuf,
}

/// The widgets of one file card, kept so events can update it in place.
struct FileRow {
    status: gtk::Label,
    icon: gtk::Image,
    size: u64,
}

#[derive(Clone)]
struct PeerRow {
    id: [u8; 32],
    name: String,
    host: String,
    addr: String,
    state: lantern_core::Presence,
    /// Refreshed by the 30 s roster poll; a beacon sighting sets it true.
    online: bool,
    group: String,
}

type RosterSig = Vec<([u8; 32], bool, u8, bool, u32, String, String, String)>;

#[derive(Default)]
struct UiState {
    peers: Vec<PeerRow>,
    selected: Option<[u8; 32]>,
    /// xid -> the file card, so events can update it.
    file_rows: HashMap<String, FileRow>,
    /// Unread arrivals per peer. Incremented when something lands for a
    /// peer that is not on screen; cleared when that peer is selected.
    unread: HashMap<[u8; 32], u32>,
    /// Trimmed search query when searching; drives sidebar mode even on 0 hits.
    search_query: String,
    /// While `search_query` is non-empty, the sidebar shows these matches.
    search_results: Vec<lantern_core::StoredMessage>,
    /// Row index -> peer id while in search mode (`None` for headings/empty state).
    search_picks: Vec<Option<[u8; 32]>>,
    /// Silences desktop notifications and announces DND presence.
    dnd: bool,
    /// Last rendered roster snapshot so idle 30s polls don't churn widgets.
    last_roster_sig: Option<RosterSig>,
    /// Delivery/opened tick labels keyed by message UUID.
    msg_ticks: HashMap<lantern_core::Uuid, gtk::Label>,
    /// Delivery (1) or opened (2) acks that arrived before send returned `mid`.
    early_acks: HashMap<lantern_core::Uuid, u8>,
    /// Cached histories per peer for instant 0ms conversation switching.
    history_cache: HashMap<[u8; 32], Vec<lantern_core::StoredMessage>>,
    /// Guard against out-of-order async history loads on rapid switching.
    select_gen: u64,
    /// Tracks consecutive-message runs `(outgoing, ts)` for tighter spacing.
    last_sender: Option<(bool, u64)>,
    /// Pending reply target `(mid, author, excerpt)`.
    reply_to: Option<(lantern_core::Uuid, String, String)>,
}

fn main() -> glib::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    // Tokio runtime on its own thread; keep a handle for command dispatch.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let rt_handle = rt.handle().clone();

    // Start the core before the UI; discovery begins immediately.
    let (event_tx, event_rx) = async_channel::unbounded::<CoreEvent>();
    let name = std::env::var("LANTERN_NAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "me".into());
    let data_dir = std::env::var("LANTERN_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            std::path::PathBuf::from(home).join(".lantern")
        });
    let discovery_port: u16 = std::env::var("LANTERN_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3939);
    let targets: Vec<u16> = std::env::var("LANTERN_TARGETS")
        .map(|s| s.split(',').filter_map(|p| p.trim().parse().ok()).collect())
        .unwrap_or_else(|_| vec![3939]);
    let broadcast = std::env::var("LANTERN_BROADCAST")
        .map(|v| v != "false")
        .unwrap_or(true);

    // The profile lock comes first, before any engine exists. Without it a
    // second launch started a whole core — beaconing a fresh QUIC port —
    // only to hand off to the running window and exit, and with the web
    // engine (lantern-gui) already on the profile, two engines answered for
    // one identity. Now there is no core unless this process owns the
    // profile. A second GTK launch still just focuses the first window
    // (GApplication does that before activate ever runs here); any other
    // holder gets told why below.
    let profile = lantern_core::lock_profile(&data_dir);
    let profile_err = profile.as_ref().err().cloned();

    let core = profile.is_ok().then(|| rt.block_on(async {
        let (core, mut events) = Core::start(CoreConfig {
            data_dir: data_dir.clone(),
            display_name: name.clone(),
            discovery_port,
            beacon_targets: targets,
            broadcast,
            group: std::env::var("LANTERN_GROUP").unwrap_or_default(),
            quic_port: 0,
            in_memory_store: false,
            // Files from verified peers fetch straight away; a stranger's
            // offer over 25 MB waits for a click. See FileOfferPending.
            auto_accept_limit: Some(25 * 1024 * 1024),
            download_dir: lantern_core::user_download_dir(),
        })
        .await
        .expect("core start");
        core.announce().await;
        // Pump events into the UI channel.
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                if event_tx.send(ev).await.is_err() {
                    break;
                }
            }
        });
        core
    }));

    let backend = core.map(|core| {
        Rc::new(Backend {
            core,
            rt: rt_handle,
            my_name: name,
            data_dir: data_dir.clone(),
        })
    });
    // Held for the life of the process.
    let _profile = profile;

    // Keep the runtime alive for the whole app lifetime.
    std::mem::forget(rt);

    // GTK applications are single-instance: a second launch hands off to the
    // first process and exits, which is right when someone clicks the
    // launcher twice. An explicit LANTERN_DATA_DIR is a different identity
    // and store, so it gets its own process — that is how two peers are
    // tested on one machine.
    let flags = if std::env::var_os("LANTERN_DATA_DIR").is_some() {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::default()
    };
    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();
    let event_rx = Rc::new(RefCell::new(Some(event_rx)));
    let window_slot: Rc<RefCell<Option<gtk::ApplicationWindow>>> =
        Rc::new(RefCell::new(None));
    app.connect_activate(move |app| {
        // Second activation = the launcher was clicked while we run in the
        // background. Bring the window back; never build the UI twice.
        if let Some(w) = window_slot.borrow().as_ref() {
            w.present();
            return;
        }
        let Some(backend) = backend.as_ref() else {
            let why = profile_err.clone().unwrap_or_default();
            *window_slot.borrow_mut() = Some(already_running_window(app, &why));
            return;
        };
        let w = build_ui(app, Rc::clone(backend), event_rx.borrow_mut().take());
        *window_slot.borrow_mut() = Some(w);
    });
    app.run()
}

/// Another engine owns this profile — usually the web version a browser
/// launcher started. Say so and which one, rather than run a second node
/// with the same identity or crash on the way up.
fn already_running_window(app: &gtk::Application, why: &str) -> gtk::ApplicationWindow {
    let w = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Lantern")
        .default_width(440)
        .resizable(false)
        .build();
    let v = gtk::Box::new(gtk::Orientation::Vertical, 10);
    v.set_margin_top(20);
    v.set_margin_bottom(18);
    v.set_margin_start(20);
    v.set_margin_end(20);
    let heading = gtk::Label::new(Some("Lantern is already running"));
    heading.add_css_class("title-3");
    heading.set_halign(gtk::Align::Start);
    let detail = gtk::Label::new(Some(&format!(
        "{why}\n\nIf that's the browser version, close it (or run \
         pkill -f lantern-gui) and open Lantern again."
    )));
    detail.set_wrap(true);
    detail.set_xalign(0.0);
    detail.set_selectable(true);
    detail.add_css_class("dim-label");
    let close = gtk::Button::with_label("Close");
    close.set_halign(gtk::Align::End);
    {
        let w = w.downgrade();
        close.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.close();
            }
        });
    }
    v.append(&heading);
    v.append(&detail);
    v.append(&close);
    w.set_child(Some(&v));
    w.present();
    w
}

// ---- small formatting helpers ------------------------------------------
// Deliberately mirrors apps/macos-native/Lantern.swift so a person on either
// platform sees the same initials, the same avatar colour for the same peer,
// and the same size units.

/// Up to two initials, matching the macOS shell's `initials()`.
fn initials(name: &str) -> String {
    name.split_whitespace()
        .take(2)
        .filter_map(|w| w.chars().next())
        .collect::<String>()
        .to_uppercase()
}

/// Which of the six avatar colours a key gets. Same arithmetic as the macOS
/// shell's `avatarColor()` — sum of the first four characters — so one peer
/// is the same colour on both platforms.
fn avatar_slot(key: &str) -> usize {
    let n: u32 = key.chars().take(4).map(|c| c as u32).sum();
    (n as usize) % 6
}

/// Local wall-clock time of a millisecond timestamp, e.g. "14:32".
fn fmt_time(ts: u64) -> String {
    glib::DateTime::from_unix_local((ts / 1000) as i64)
        .and_then(|d| d.format("%H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Matches the macOS shell's `fmtSize()`.
fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// `/home/u/Downloads` → `~/Downloads`, so a status line stays readable.
/// Good enough for "show it in the chat": the extensions people actually
/// paste and drop. Anything else stays a file card.
fn is_image(path: &std::path::Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
    )
}

fn abbreviate_home(path: &std::path::Path) -> String {
    let Some(home) = std::env::var_os("HOME") else {
        return path.display().to_string();
    };
    match path.strip_prefix(std::path::PathBuf::from(home)) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The local paths in a drop. A multi-file drag arrives as one FileList, a
/// single file as a bare File, depending on the source application. Only
/// local paths count: the core streams from disk, and invariant 7 forbids the
/// shell fetching anything off the link.
fn dropped_paths(value: &glib::Value) -> Vec<std::path::PathBuf> {
    if let Ok(list) = value.get::<gdk::FileList>() {
        return list.files().iter().filter_map(|f| f.path()).collect();
    }
    if let Ok(file) = value.get::<gio::File>() {
        return file.path().into_iter().collect();
    }
    Vec::new()
}

/// A round, coloured initials badge.
fn avatar(name: &str, key: &str, size: i32) -> gtk::Label {
    let a = gtk::Label::new(Some(&initials(name)));
    a.add_css_class("lantern-avatar");
    a.add_css_class(&format!("lantern-av-{}", avatar_slot(key)));
    a.set_size_request(size, size);
    a.set_valign(gtk::Align::Start);
    a
}

const STYLE: &str = "
.lantern-unread {
    background-color: alpha(currentColor, 0.16);
    border-radius: 999px;
    padding: 0 8px;
    font-size: 0.85em;
    font-weight: bold;
}
.lantern-drop-active { background-color: alpha(currentColor, 0.06); }
.lantern-avatar {
    color: #ffffff;
    font-weight: 700;
    font-size: 0.8em;
    border-radius: 999px;
}
.lantern-av-0 { background-color: #6b5ce8; }
.lantern-av-1 { background-color: #0f8a73; }
.lantern-av-2 { background-color: #c2400d; }
.lantern-av-3 { background-color: #7d3bed; }
.lantern-av-4 { background-color: #0369a1; }
.lantern-av-5 { background-color: #bf175c; }
/* Outgoing bubbles use the platform accent fill with high-contrast foreground
   text; incoming bubbles use a distinct elevated card fill + asymmetrical corner
   tails so sender vs receiver stays unmistakable even on long messages.
   Laltain green stays reserved for the mark (brand guide §04). */
.lantern-bubble {
    border-radius: 16px;
    padding: 8px 13px;
}
.lantern-bubble-in {
    background-color: alpha(currentColor, 0.09);
    border: 1px solid alpha(currentColor, 0.11);
    border-radius: 16px 16px 16px 4px;
}
.lantern-bubble-out {
    background-color: @theme_selected_bg_color;
    color: @theme_selected_fg_color;
    border-radius: 16px 16px 4px 16px;
}
.lantern-bubble-out label,
.lantern-bubble-out image {
    color: @theme_selected_fg_color;
}
.lantern-bubble-out .dim-label {
    color: alpha(@theme_selected_fg_color, 0.80);
}
.lantern-bubble-out selection {
    background-color: alpha(@theme_selected_fg_color, 0.28);
    color: @theme_selected_fg_color;
}
.lantern-bubble-out.lantern-filecard {
    border: 1px solid alpha(@theme_selected_fg_color, 0.26);
}
.lantern-row {
    transition: opacity 460ms cubic-bezier(0.22, 1, 0.36, 1),
                transform 500ms cubic-bezier(0.22, 1, 0.36, 1);
}
.lantern-row-enter {
    opacity: 0;
    transform: translateY(14px);
}
.lantern-quote {
    border-left: 3px solid @theme_selected_bg_color;
    padding: 3px 8px;
    margin-bottom: 2px;
    background-color: alpha(currentColor, 0.05);
    border-radius: 0 6px 6px 0;
    font-size: 0.86em;
}
.lantern-reply-strip {
    padding: 6px 12px;
    background-color: alpha(currentColor, 0.05);
    border-top: 1px solid alpha(currentColor, 0.12);
}
.lantern-offline-note {
    padding: 6px 12px;
    background-color: alpha(currentColor, 0.05);
    border-bottom: 1px solid alpha(currentColor, 0.10);
    font-size: 0.88em;
}
.lantern-reply-btn {
    min-width: 20px;
    min-height: 20px;
    padding: 0 4px;
    font-size: 0.85em;
}
.lantern-filecard {
    border-radius: 10px;
    padding: 10px;
    background-color: alpha(currentColor, 0.06);
    border: 1px solid alpha(currentColor, 0.14);
}
.lantern-banner {
    background-color: alpha(currentColor, 0.10);
    padding: 6px 12px;
}
.lantern-meta { font-size: 0.8em; }
/* Presence has a colour and a word (the row's subtitle says it too), so it
   never rests on hue alone. */
.lantern-dot { font-size: 0.7em; }
/* Sidebar names read small at the label default next to the conversation;
   the subtitle was the 0.8em meta size, which was smaller still. */
.lantern-peer-name { font-size: 1.12em; font-weight: 600; }
.lantern-peer-sub { font-size: 0.9em; }
.lantern-peer-row:drop(active) {
    background-color: alpha(@theme_selected_bg_color, 0.22);
    border-radius: 8px;
}
.lantern-dot-on { color: #2ec27e; }
.lantern-dot-away { color: #e5a50a; }
.lantern-dot-dnd { color: #e01b24; }
.lantern-dot-off { color: alpha(currentColor, 0.35); }
.lantern-linknote {
    margin: 6px;
    padding: 8px 10px;
    border-radius: 8px;
    background-color: alpha(#e5a50a, 0.14);
    border: 1px solid alpha(#e5a50a, 0.45);
}
.lantern-drop-hint {
    padding: 18px 26px;
    border-radius: 14px;
    border: 2px dashed @theme_selected_bg_color;
    background-color: alpha(@theme_bg_color, 0.94);
    font-weight: bold;
}
";

fn build_ui(
    app: &gtk::Application,
    backend: Rc<Backend>,
    event_rx: Option<async_channel::Receiver<CoreEvent>>,
) -> gtk::ApplicationWindow {
    let state = Rc::new(RefCell::new(UiState::default()));

    let css = gtk::CssProvider::new();
    css.load_from_data(STYLE);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    // ---- widgets --------------------------------------------------------
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Lantern")
        .default_width(1080)
        .default_height(720)
        .build();

    let header = gtk::HeaderBar::new();
    let me_words = backend.core.fingerprint_words().join(" · ");
    let subtitle = gtk::Label::new(Some("🔒 encrypted · LAN only"));
    subtitle.add_css_class("dim-label");
    subtitle.set_tooltip_text(Some(&format!("Your safety words: {me_words}")));
    header.pack_end(&subtitle);

    // "Look who's there now" — sends a Ping, which every node answers,
    // instead of waiting out the heartbeat.
    let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh_btn.set_tooltip_text(Some("Look for devices on this network now"));
    header.pack_start(&refresh_btn);

    let update_btn = gtk::Button::from_icon_name("software-update-available-symbolic");
    update_btn.set_tooltip_text(Some("Check for updates"));
    header.pack_start(&update_btn);

    let away_btn = gtk::ToggleButton::new();
    away_btn.set_icon_name("alarm-symbolic");
    away_btn.set_tooltip_text(Some("Away — tell the network you're not looking"));
    header.pack_start(&away_btn);

    let dnd_btn = gtk::ToggleButton::new();
    dnd_btn.set_icon_name("notifications-disabled-symbolic");
    dnd_btn.set_tooltip_text(Some("Do Not Disturb — silence popups and tell the network"));
    header.pack_start(&dnd_btn);

    {
        let backend = Rc::clone(&backend);
        let state = Rc::clone(&state);
        let dnd_btn = dnd_btn.clone();
        away_btn.connect_toggled(move |b| {
            if b.is_active() {
                if dnd_btn.is_active() {
                    dnd_btn.set_active(false);
                }
                state.borrow_mut().dnd = false;
                let core = Arc::clone(&backend.core);
                backend.rt.spawn(async move {
                    core.set_presence(lantern_core::Presence::Away, "").await;
                });
            } else if !dnd_btn.is_active() {
                let core = Arc::clone(&backend.core);
                backend.rt.spawn(async move {
                    core.set_presence(lantern_core::Presence::Active, "").await;
                });
            }
        });
    }
    {
        let backend = Rc::clone(&backend);
        let state = Rc::clone(&state);
        let away_btn = away_btn.clone();
        dnd_btn.connect_toggled(move |b| {
            if b.is_active() {
                if away_btn.is_active() {
                    away_btn.set_active(false);
                }
                state.borrow_mut().dnd = true;
                let core = Arc::clone(&backend.core);
                backend.rt.spawn(async move {
                    core.set_presence(lantern_core::Presence::Dnd, "").await;
                });
            } else {
                state.borrow_mut().dnd = false;
                if !away_btn.is_active() {
                    let core = Arc::clone(&backend.core);
                    backend.rt.spawn(async move {
                        core.set_presence(lantern_core::Presence::Active, "").await;
                    });
                }
            }
        });
    }

    window.set_titlebar(Some(&header));

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_position(280);
    paned.set_shrink_start_child(false);
    paned.set_shrink_end_child(false);

    // Left: peers
    let peer_list = gtk::ListBox::new();
    peer_list.add_css_class("navigation-sidebar");
    let peers_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&peer_list)
        .build();
    let empty_label = gtk::Label::new(Some(
        "Nobody else yet.\n\nStart Lantern on another machine\non this network and it appears here.",
    ));
    empty_label.add_css_class("dim-label");
    empty_label.set_margin_top(24);
    empty_label.set_wrap(true);
    // Search across every conversation, live while typing. While the entry
    // has text, the sidebar shows matching messages; clearing it (or picking
    // a result) restores the roster.
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Search messages…"));
    search_entry.set_margin_top(6);
    search_entry.set_margin_start(6);
    search_entry.set_margin_end(6);

    // Why the roster might be empty when the cause is on this machine: the
    // OS refusing every beacon, or no network at all. Hidden while all is
    // well; LinkChanged shows and clears it.
    let link_note = gtk::Label::new(None);
    link_note.add_css_class("lantern-linknote");
    link_note.set_wrap(true);
    link_note.set_xalign(0.0);
    link_note.set_visible(false);

    let left_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    left_box.append(&search_entry);
    left_box.append(&link_note);
    left_box.append(&empty_label);
    left_box.append(&peers_scroll);
    peers_scroll.set_vexpand(true);
    paned.set_start_child(Some(&left_box));

    // Right: conversation
    let right = gtk::Box::new(gtk::Orientation::Vertical, 0);

    // Conversation header: avatar, name, host · addr, verify state.
    let head_avatar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let conv_title = gtk::Label::new(Some("Select someone to start"));
    conv_title.add_css_class("heading");
    conv_title.set_halign(gtk::Align::Start);
    let conv_sub = gtk::Label::new(None);
    conv_sub.add_css_class("dim-label");
    conv_sub.add_css_class("lantern-meta");
    conv_sub.set_halign(gtk::Align::Start);
    let head_text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    head_text.append(&conv_title);
    head_text.append(&conv_sub);
    let head_left = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    head_left.append(&head_avatar);
    head_left.append(&head_text);
    head_left.set_margin_start(12);

    let verify_btn = gtk::Button::with_label("Verify identity");
    verify_btn.set_sensitive(false);
    verify_btn.set_valign(gtk::Align::Center);

    let clear_btn = gtk::Button::from_icon_name("edit-clear-all-symbolic");
    clear_btn.set_tooltip_text(Some("Clear this conversation"));
    clear_btn.set_sensitive(false);
    clear_btn.set_valign(gtk::Align::Center);

    let head_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    head_actions.append(&clear_btn);
    head_actions.append(&verify_btn);

    let title_row = gtk::CenterBox::new();
    title_row.set_start_widget(Some(&head_left));
    title_row.set_end_widget(Some(&head_actions));
    title_row.set_margin_top(8);
    title_row.set_margin_bottom(8);
    title_row.set_margin_end(12);
    right.append(&title_row);
    right.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    // Transient error banner, mirroring the macOS shell's flash().
    let banner = gtk::Label::new(None);
    banner.add_css_class("lantern-banner");
    banner.set_wrap(true);
    banner.set_visible(false);
    right.append(&banner);

    // Offline notice when selected peer has stopped beaconing.
    let offline_note = gtk::Label::new(None);
    offline_note.add_css_class("lantern-offline-note");
    offline_note.add_css_class("dim-label");
    offline_note.set_xalign(0.0);
    offline_note.set_wrap(true);
    offline_note.set_visible(false);
    right.append(&offline_note);

    // Messages. A plain Box, not a ListBox — bubbles align themselves and
    // rows are not selectable.
    let msg_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    msg_box.set_margin_top(12);
    msg_box.set_margin_bottom(12);
    msg_box.set_margin_start(14);
    msg_box.set_margin_end(14);
    let msg_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&msg_box)
        .vexpand(true)
        .build();

    // Placeholder shown until a peer is picked.
    let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 8);
    placeholder.set_valign(gtk::Align::Center);
    placeholder.set_halign(gtk::Align::Center);
    let ph_icon = gtk::Image::from_icon_name("system-users-symbolic");
    ph_icon.set_pixel_size(48);
    ph_icon.add_css_class("dim-label");
    let ph_title = gtk::Label::new(Some("Select someone to start"));
    ph_title.add_css_class("title-3");
    let ph_sub = gtk::Label::new(Some(
        "Messages and files go straight to their machine.\nNo server, no cloud, nothing in between.",
    ));
    ph_sub.add_css_class("dim-label");
    ph_sub.set_justify(gtk::Justification::Center);
    let ph_again = gtk::Button::with_label("Look again");
    ph_again.set_halign(gtk::Align::Center);
    ph_again.set_margin_top(6);
    placeholder.append(&ph_icon);
    placeholder.append(&ph_title);
    placeholder.append(&ph_sub);
    placeholder.append(&ph_again);

    let stack = gtk::Stack::new();
    stack.add_named(&placeholder, Some("empty"));
    stack.add_named(&msg_scroll, Some("messages"));
    stack.set_visible_child_name("empty");
    stack.set_vexpand(true);

    // Drawn over the conversation while a file is dragged anywhere on it.
    let drop_hint = gtk::Label::new(None);
    drop_hint.add_css_class("lantern-drop-hint");
    drop_hint.set_halign(gtk::Align::Center);
    drop_hint.set_valign(gtk::Align::Center);
    drop_hint.set_justify(gtk::Justification::Center);
    drop_hint.set_can_target(false);
    drop_hint.set_visible(false);
    let stack_overlay = gtk::Overlay::new();
    stack_overlay.set_child(Some(&stack));
    stack_overlay.add_overlay(&drop_hint);
    stack_overlay.set_vexpand(true);
    right.append(&stack_overlay);

    let reply_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    reply_bar.add_css_class("lantern-reply-strip");
    reply_bar.set_visible(false);
    let reply_lbl = gtk::Label::new(None);
    reply_lbl.set_hexpand(true);
    reply_lbl.set_xalign(0.0);
    reply_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let reply_cancel = gtk::Button::from_icon_name("window-close-symbolic");
    reply_cancel.add_css_class("flat");
    reply_cancel.set_tooltip_text(Some("Cancel reply (Esc)"));
    reply_bar.append(&reply_lbl);
    reply_bar.append(&reply_cancel);
    right.append(&reply_bar);

    let composer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    composer.set_margin_top(8);
    composer.set_margin_bottom(10);
    composer.set_margin_start(10);
    composer.set_margin_end(10);
    let attach_btn = gtk::Button::from_icon_name("mail-attachment-symbolic");
    attach_btn.set_tooltip_text(Some("Send a file"));
    let seal_btn = gtk::ToggleButton::new();
    seal_btn.set_icon_name("channel-secure-symbolic");
    seal_btn.set_tooltip_text(Some(
        "Seal — they see a closed envelope until they open it, and you see when they do",
    ));
    let entry = gtk::Entry::builder()
        .placeholder_text("Message…")
        .hexpand(true)
        .build();
    let send_btn = gtk::Button::with_label("Send");
    send_btn.add_css_class("suggested-action");
    send_btn.set_sensitive(false);
    composer.append(&attach_btn);
    composer.append(&seal_btn);
    composer.append(&entry);
    composer.append(&send_btn);
    right.append(&composer);

    paned.set_end_child(Some(&right));
    window.set_child(Some(&paned));

    // ---- helpers --------------------------------------------------------

    // Transient banner, auto-hiding. Failures used to be swallowed entirely.
    let flash = {
        let banner = banner.clone();
        move |text: &str| {
            banner.set_text(text);
            banner.set_visible(true);
            let banner = banner.clone();
            glib::timeout_add_seconds_local_once(6, move || banner.set_visible(false));
        }
    };

    // An update replaces the running binaries, so the Lantern that starts one
    // never sees it finish — this launch is the first that can say how it
    // went. take_unseen_result reports each outcome exactly once.
    if let Some(st) = lantern_core::update::take_unseen_result(&backend.data_dir) {
        flash(&if st.succeeded() {
            format!("Updated to {} while you were away.", st.commit)
        } else {
            format!("The last update failed at {}: {}", st.step, st.message)
        });
    }

    // Auto-scroll.
    //
    // Appending a row does not move the adjustment until GTK has allocated
    // the new widget, and allocation runs on the frame clock — after any idle
    // callback we could schedule here. Scrolling from an idle therefore reads
    // the previous upper bound and stops one message short, which is exactly
    // the "it doesn't follow my own messages" symptom. The bottom is also
    // `upper - page_size`, not `upper`.
    //
    // So let the adjustment announce when it has grown, and follow only when
    // the view is already parked at the bottom: someone who scrolled up to
    // read should not be yanked back down because a message arrived.
    //
    // A row's height is unknown until GTK allocates it, and a wrapped label
    // or an inline image can take more than one layout pass to settle, each
    // pushing the bottom further down. Pinning across a fixed number of
    // frames (four, until 9 Nov 2026) still lost to that: the newest message
    // ended up hidden under the composer. So `stick` records whether the
    // view is parked at the end — the user's own scrolling sets and clears
    // it — and while it's set, every change in content height (`upper`) or
    // visible height (`page-size`, the window resized) follows the end down
    // once that layout pass is done.
    let stick = Rc::new(std::cell::Cell::new(true));
    let scroll_queued = Rc::new(std::cell::Cell::new(false));
    {
        let adj = msg_scroll.vadjustment();
        let s = Rc::clone(&stick);
        adj.connect_value_changed(move |a| {
            s.set(a.value() >= a.upper() - a.page_size() - 24.0);
        });
        let follow = {
            let s = Rc::clone(&stick);
            let queued = Rc::clone(&scroll_queued);
            move |a: &gtk::Adjustment| {
                if !s.get() || queued.replace(true) {
                    return;
                }
                // Coalesce multi-pass layout growth into one idle scroll per frame.
                let a = a.clone();
                let q = Rc::clone(&queued);
                glib::idle_add_local_once(move || {
                    q.set(false);
                    a.set_value(a.upper() - a.page_size());
                });
            }
        };
        adj.connect_upper_notify(follow.clone());
        adj.connect_page_size_notify(follow);
    }
    let pin_to_bottom = {
        let msg_scroll = msg_scroll.clone();
        let stick = Rc::clone(&stick);
        move || {
            stick.set(true);
            let a = msg_scroll.vadjustment();
            a.set_value(a.upper() - a.page_size());
        }
    };

    let set_reply = {
        let state = Rc::clone(&state);
        let reply_bar = reply_bar.clone();
        let reply_lbl = reply_lbl.clone();
        let entry = entry.clone();
        move |target: Option<(lantern_core::Uuid, String, String)>| {
            if let Some((mid, who, text)) = target {
                let excerpt: String = text.chars().take(90).collect();
                reply_lbl.set_text(&format!("Replying to {who}: {excerpt}"));
                reply_bar.set_visible(true);
                state.borrow_mut().reply_to = Some((mid, who, excerpt));
                entry.grab_focus();
            } else {
                state.borrow_mut().reply_to = None;
                reply_bar.set_visible(false);
            }
        }
    };
    {
        let set_reply = set_reply.clone();
        reply_cancel.connect_clicked(move |_| set_reply(None));
    }

    // One chat row: unmistakable right-aligned accent outgoing bubbles vs
    // left-aligned peer-avatar card incoming bubbles, with opposite-side gutters
    // so even long messages never span full width, and optional smooth
    // iMessage-like reveal animation for live arrivals.
    let append_row = {
        let msg_box = msg_box.clone();
        let pin_to_bottom = pin_to_bottom.clone();
        let stick = Rc::clone(&stick);
        let state = Rc::clone(&state);
        move |outgoing: bool,
              sender: &str,
              key: &str,
              ts: u64,
              delivery: Option<u8>,
              quote: Option<(&str, &str)>,
              body: &gtk::Widget,
              animate: bool|
              -> (Option<gtk::Label>, glib::WeakRef<gtk::Widget>) {
            let same_run = {
                let mut st = state.borrow_mut();
                let same = st.last_sender.is_some_and(|(was_out, prev_ts)| {
                    was_out == outgoing && ts.saturating_sub(prev_ts) <= 5 * 60 * 1000
                });
                st.last_sender = Some((outgoing, ts));
                same
            };

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("lantern-row");
            row.set_halign(gtk::Align::Fill);
            row.set_margin_top(if same_run { 2 } else { 10 });
            row.set_margin_bottom(1);

            let column = gtk::Box::new(gtk::Orientation::Vertical, 3);

            // Sender caption only when an incoming turn starts; side + accent
            // already identifies our own outgoing messages without clutter.
            if !outgoing && !same_run {
                let who = gtk::Label::new(Some(sender));
                who.add_css_class("caption-heading");
                who.add_css_class("dim-label");
                who.add_css_class("lantern-meta");
                who.set_halign(gtk::Align::Start);
                who.set_margin_start(4);
                column.append(&who);
            }

            if let Some((q_who, q_text)) = quote {
                let qbox = gtk::Box::new(gtk::Orientation::Vertical, 1);
                qbox.add_css_class("lantern-quote");
                qbox.set_halign(if outgoing {
                    gtk::Align::End
                } else {
                    gtk::Align::Start
                });
                let qw = gtk::Label::new(Some(q_who));
                qw.add_css_class("caption-heading");
                qw.set_halign(gtk::Align::Start);
                let qt = gtk::Label::new(Some(q_text));
                qt.add_css_class("dim-label");
                qt.set_halign(gtk::Align::Start);
                qt.set_ellipsize(gtk::pango::EllipsizeMode::End);
                qt.set_max_width_chars(38);
                qbox.append(&qw);
                qbox.append(&qt);
                column.append(&qbox);
            }

            body.add_css_class("lantern-bubble");
            body.add_css_class(if outgoing {
                "lantern-bubble-out"
            } else {
                "lantern-bubble-in"
            });

            // Footer meta (time + delivery ticks) tucked neatly below the bubble.
            let meta = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            meta.add_css_class("lantern-meta");
            meta.set_margin_start(4);
            meta.set_margin_end(4);
            let when = gtk::Label::new(Some(&fmt_time(ts)));
            when.add_css_class("dim-label");
            meta.append(&when);
            let tick_lbl = delivery.map(|d| {
                let (txt, tip) = match d {
                    2 => ("✓✓ opened", "Opened"),
                    1 => ("✓✓", "Delivered"),
                    _ => ("✓", "Sending…"),
                };
                let tick = gtk::Label::new(Some(txt));
                tick.add_css_class("dim-label");
                tick.set_tooltip_text(Some(tip));
                meta.append(&tick);
                tick
            });

            let gutter = || {
                let g = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                g.set_size_request(72, 1);
                g.set_hexpand(true);
                g
            };

            if outgoing {
                meta.set_halign(gtk::Align::End);
                body.set_halign(gtk::Align::End);
                column.set_halign(gtk::Align::End);
                column.append(body);
                column.append(&meta);
                row.append(&gutter());
                row.append(&column);
            } else {
                let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                spacer.set_size_request(28, 1);
                meta.set_halign(gtk::Align::Start);
                body.set_halign(gtk::Align::Start);
                column.set_halign(gtk::Align::Start);
                column.append(body);
                column.append(&meta);
                if same_run {
                    row.append(&spacer);
                } else {
                    row.append(&avatar(sender, key, 28));
                }
                row.append(&column);
                row.append(&gutter());
            }

            let top_weak = if animate {
                row.add_css_class("lantern-row-enter");
                let revealer = gtk::Revealer::builder()
                    .transition_type(gtk::RevealerTransitionType::SlideUp)
                    .transition_duration(500)
                    .reveal_child(false)
                    .build();
                revealer.set_child(Some(&row));
                msg_box.append(&revealer);
                if outgoing {
                    stick.set(true);
                }
                let w = revealer.upcast_ref::<gtk::Widget>().downgrade();
                let rev = revealer.clone();
                let row_anim = row.clone();
                glib::timeout_add_local_once(
                    std::time::Duration::from_millis(16),
                    move || {
                        rev.set_reveal_child(true);
                        row_anim.remove_css_class("lantern-row-enter");
                    },
                );
                w
            } else {
                msg_box.append(&row);
                if outgoing {
                    pin_to_bottom();
                }
                row.upcast_ref::<gtk::Widget>().downgrade()
            };
            (tick_lbl, top_weak)
        }
    };

    let append_text = {
        let append_row = append_row.clone();
        let backend = Rc::clone(&backend);
        let state = Rc::clone(&state);
        let flash = flash.clone();
        let set_reply = set_reply.clone();
        move |outgoing: bool,
              sender: &str,
              key: &str,
              ts: u64,
              delivery: Option<u8>,
              text: &str,
              mid: Option<lantern_core::Uuid>,
              quote: Option<(&str, &str)>,
              animate: bool|
              -> Option<gtk::Label> {
            let lbl = gtk::Label::new(Some(text));
            lbl.set_wrap(true);
            lbl.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            lbl.set_selectable(true);
            lbl.set_xalign(0.0);
            lbl.set_max_width_chars(44);
            let row_slot: Rc<RefCell<Option<glib::WeakRef<gtk::Widget>>>> =
                Rc::new(RefCell::new(None));
            if let Some(mid) = mid {
                let group = gio::SimpleActionGroup::new();
                let reply = gio::SimpleAction::new("reply", None);
                {
                    let set_reply = set_reply.clone();
                    let who = sender.to_string();
                    let body = text.to_string();
                    reply.connect_activate(move |_, _| {
                        set_reply(Some((mid, who.clone(), body.clone())));
                    });
                }
                let delete = gio::SimpleAction::new("delete", None);
                let backend = Rc::clone(&backend);
                let state = Rc::clone(&state);
                let flash = flash.clone();
                let row_slot_del = Rc::clone(&row_slot);
                delete.connect_activate(move |_, _| {
                    if let Some(row) = row_slot_del.borrow().as_ref().and_then(|w| w.upgrade()) {
                        if let Some(list) = row.parent().and_then(|p| p.downcast::<gtk::Box>().ok()) {
                            list.remove(&row);
                        }
                    }
                    let sel = state.borrow().selected;
                    if let Some(peer) = sel {
                        if let Some(cached) = state.borrow_mut().history_cache.get_mut(&peer) {
                            cached.retain(|m| m.mid != mid);
                        }
                    }
                    let core = Arc::clone(&backend.core);
                    backend.rt.spawn(async move {
                        core.delete_message(&mid);
                    });
                    flash("Deleted from this machine. The other side keeps their copy.");
                });
                group.add_action(&reply);
                group.add_action(&delete);
                lbl.insert_action_group("msg", Some(&group));
                let menu = gio::Menu::new();
                menu.append(Some("Reply"), Some("msg.reply"));
                menu.append(Some("Delete from This Machine"), Some("msg.delete"));
                lbl.set_extra_menu(Some(&menu));
            }
            let (tick, top_weak) = append_row(
                outgoing,
                sender,
                key,
                ts,
                delivery,
                quote,
                lbl.upcast_ref::<gtk::Widget>(),
                animate,
            );
            *row_slot.borrow_mut() = Some(top_weak);
            if let (Some(mid), Some(tick_lbl)) = (mid, tick.as_ref()) {
                let mut st = state.borrow_mut();
                if let Some(ack) = st.early_acks.remove(&mid) {
                    tick_lbl.set_text(if ack >= 2 { "✓✓ opened" } else { "✓✓" });
                    tick_lbl.set_tooltip_text(Some(if ack >= 2 { "Opened" } else { "Delivered" }));
                }
                st.msg_ticks.insert(mid, tick_lbl.clone());
            }
            tick
        }
    };

    // A sealed message shows as a closed envelope until clicked. The text
    // is already on disk (history has it); withholding is presentation plus
    // the opened-ack — which is the part the sender actually sees.
    let append_sealed = {
        let append_row = append_row.clone();
        let backend = Rc::clone(&backend);
        move |sender: &str,
              key: &str,
              ts: u64,
              mid: lantern_core::Uuid,
              peer: [u8; 32],
              animate: bool| {
            let btn = gtk::Button::with_label("🔒 Sealed message — click to open");
            btn.add_css_class("flat");
            let backend = Rc::clone(&backend);
            btn.connect_clicked(move |b| {
                let core = Arc::clone(&backend.core);
                backend.rt.spawn(async move {
                    core.open_message(mid).await;
                });
                // ponytail: text looked up from the last 200; a seal older
                // than that reveals on the next conversation open instead.
                let text = backend
                    .core
                    .history(&peer, 200)
                    .into_iter()
                    .find(|m| m.mid == mid)
                    .map(|m| m.text)
                    .unwrap_or_else(|| "(reopen the conversation to read)".into());
                b.set_label(&text);
                b.set_sensitive(false);
            });
            append_row(
                false,
                sender,
                key,
                ts,
                None,
                None,
                btn.upcast_ref::<gtk::Widget>(),
                animate,
            );
        }
    };

    // An image lands as a picture in the thread, not a file card — ipmsg's
    // inline images ride its file transfer too; the only difference is the
    // rendering.
    let append_picture = {
        let append_row = append_row.clone();
        move |outgoing: bool, sender: &str, key: &str, ts: u64, path: &std::path::Path, animate: bool| {
            let pic = gtk::Picture::for_filename(path);
            pic.set_can_shrink(true);
            pic.set_height_request(220);
            let click = gtk::GestureClick::new();
            let uri = format!("file://{}", path.display());
            click.connect_released(move |_, _, _, _| {
                let _ = gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>);
            });
            pic.add_controller(click);
            append_row(
                outgoing,
                sender,
                key,
                ts,
                None,
                None,
                pic.upcast_ref::<gtk::Widget>(),
                animate,
            );
        }
    };

    let append_file = {
        let append_row = append_row.clone();
        let state = Rc::clone(&state);
        move |outgoing: bool,
              sender: &str,
              key: &str,
              ts: u64,
              xid: &str,
              name: &str,
              size: u64,
              status: &str,
              animate: bool| {
            let card = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            card.add_css_class("lantern-filecard");
            let icon = gtk::Image::from_icon_name("document-send-symbolic");
            icon.set_pixel_size(28);
            let v = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let n = gtk::Label::new(Some(name));
            n.set_halign(gtk::Align::Start);
            n.set_wrap(true);
            n.set_max_width_chars(32);
            let s = gtk::Label::new(Some(&format!("{} · {status}", fmt_size(size))));
            s.set_halign(gtk::Align::Start);
            s.add_css_class("dim-label");
            s.add_css_class("lantern-meta");
            v.append(&n);
            v.append(&s);
            card.append(&icon);
            card.append(&v);
            state.borrow_mut().file_rows.insert(
                xid.to_string(),
                FileRow {
                    status: s.clone(),
                    icon: icon.clone(),
                    size,
                },
            );
            append_row(
                outgoing,
                sender,
                key,
                ts,
                None,
                None,
                card.upcast_ref::<gtk::Widget>(),
                animate,
            );
        }
    };

    // Update a file card in place. The size comes from the row rather than
    // being re-parsed out of the label, which the live rate keeps rewriting.
    let set_file_state = {
        let state = Rc::clone(&state);
        move |xid: &str, status: &str, icon_name: &str| {
            if let Some(row) = state.borrow().file_rows.get(xid) {
                row.status
                    .set_text(&format!("{} · {status}", fmt_size(row.size)));
                row.icon.set_icon_name(Some(icon_name));
            }
        }
    };

    // Live progress → "12.3 MB of 50.0 MB · 8.4 MB/s · 12s left".
    //
    // The rate and ETA come measured and smoothed from the core (see
    // core::rate) — this shell used to run its own EMA here, which was the
    // "four shells dividing badly in four different ways" the core module
    // exists to prevent. Events are already clock-paced, so no throttling
    // either. Render, nothing else.
    let set_file_progress = {
        let state = Rc::clone(&state);
        move |xid: &str, bytes: u64, total: u64, bps: Option<u64>, eta_s: Option<u64>| {
            let st = state.borrow();
            let Some(row) = st.file_rows.get(xid) else {
                return;
            };
            let mut line = format!("{} of {}", fmt_size(bytes), fmt_size(total));
            if let Some(bps) = bps {
                line.push_str(&format!(" · {}/s", fmt_size(bps)));
            }
            if let Some(eta) = eta_s {
                line.push_str(&format!(" · {eta}s left"));
            }
            row.status.set_text(&line);
        }
    };

    // Dropping a file on a person sends it to them. The rows are rebuilt by
    // refresh_peers, which exists before the send path does, so the handler
    // is filled in once it can be (see "drop files onto a person").
    type RowDrop = Rc<dyn Fn([u8; 32], Vec<std::path::PathBuf>)>;
    let row_drop: Rc<RefCell<Option<RowDrop>>> = Rc::new(RefCell::new(None));

    let refresh_peers = {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let peer_list = peer_list.clone();
        let empty_label = empty_label.clone();
        let ph_title = ph_title.clone();
        let ph_sub = ph_sub.clone();
        let ph_again = ph_again.clone();
        let row_drop = Rc::clone(&row_drop);
        move || {
            let mut st = state.borrow_mut();
            // Skip widget rebuilds during 30s polls when nothing visible changed.
            if st.search_query.is_empty() {
                let sig: RosterSig = st
                    .peers
                    .iter()
                    .map(|p| {
                        let unread = st.unread.get(&p.id).copied().unwrap_or(0);
                        let ver = backend.core.is_verified(&p.id);
                        (
                            p.id,
                            p.online,
                            p.state as u8,
                            ver,
                            unread,
                            p.name.clone(),
                            p.host.clone(),
                            p.group.clone(),
                        )
                    })
                    .collect();
                if st.last_roster_sig.as_ref() == Some(&sig) {
                    return;
                }
                st.last_roster_sig = Some(sig);
            } else {
                st.last_roster_sig = None;
            }
            while let Some(child) = peer_list.first_child() {
                peer_list.remove(&child);
            }
            // With nobody found, the placeholder says what to check instead
            // of "select someone" with nobody to select.
            if st.peers.is_empty() {
                ph_title.set_text("Looking for people on this network…");
                ph_sub.set_text(
                    "Check that Lantern is open on the other machine, and that both\n\
                     are on the same network — a guest Wi-Fi usually keeps devices apart.",
                );
            } else {
                ph_title.set_text("Select someone to start");
                ph_sub.set_text(
                    "Messages and files go straight to their machine.\n\
                     No server, no cloud, nothing in between.",
                );
            }
            ph_again.set_visible(st.peers.is_empty());
            if !st.search_query.is_empty() {
                empty_label.set_visible(false);
                st.search_picks.clear();
                let q_low = st.search_query.to_lowercase();
                let matched_peers: Vec<PeerRow> = st
                    .peers
                    .iter()
                    .filter(|p| {
                        p.name.to_lowercase().contains(&q_low)
                            || p.host.to_lowercase().contains(&q_low)
                            || p.group.to_lowercase().contains(&q_low)
                    })
                    .cloned()
                    .collect();
                let mut picks: Vec<Option<[u8; 32]>> = Vec::new();
                if matched_peers.is_empty() && st.search_results.is_empty() {
                    let none = gtk::Label::new(Some(&format!(
                        "No chats or messages match “{}”.",
                        st.search_query
                    )));
                    none.add_css_class("dim-label");
                    none.set_margin_top(12);
                    none.set_margin_start(10);
                    none.set_margin_end(8);
                    none.set_halign(gtk::Align::Start);
                    none.set_wrap(true);
                    peer_list.append(&none);
                    picks.push(None);
                    st.search_picks = picks;
                    return;
                }
                for p in matched_peers {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                    row.set_margin_top(6);
                    row.set_margin_bottom(6);
                    row.set_margin_start(10);
                    row.set_margin_end(8);
                    row.append(&avatar(&p.name, &hex::encode(p.id), 32));
                    let v = gtk::Box::new(gtk::Orientation::Vertical, 1);
                    let n = gtk::Label::new(Some(&p.name));
                    n.add_css_class("lantern-peer-name");
                    n.set_halign(gtk::Align::Start);
                    let h = gtk::Label::new(Some(&p.host));
                    h.add_css_class("dim-label");
                    h.add_css_class("lantern-peer-sub");
                    h.set_halign(gtk::Align::Start);
                    v.append(&n);
                    v.append(&h);
                    row.append(&v);
                    peer_list.append(&row);
                    picks.push(Some(p.id));
                }
                for m in &st.search_results {
                    let who = st
                        .peers
                        .iter()
                        .find(|p| p.id == m.peer_id)
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| hex::encode(&m.peer_id[..4]));
                    let row = gtk::Box::new(gtk::Orientation::Vertical, 1);
                    row.set_margin_top(6);
                    row.set_margin_bottom(6);
                    row.set_margin_start(10);
                    row.set_margin_end(8);
                    let head = gtk::Label::new(Some(&format!(
                        "{} · {}",
                        if m.outgoing { "you" } else { who.as_str() },
                        fmt_time(m.ts)
                    )));
                    head.add_css_class("caption-heading");
                    head.set_halign(gtk::Align::Start);
                    // Found, not read out — a search result is no place to
                    // break a seal.
                    let body = gtk::Label::new(Some(if m.sealed && !m.outgoing {
                        "🔒 Sealed message"
                    } else {
                        m.text.as_str()
                    }));
                    body.set_halign(gtk::Align::Start);
                    body.add_css_class("dim-label");
                    body.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    body.set_max_width_chars(30);
                    row.append(&head);
                    row.append(&body);
                    peer_list.append(&row);
                    picks.push(Some(m.peer_id));
                }
                st.search_picks = picks;
                return;
            }
            empty_label.set_visible(st.peers.is_empty());
            // The list is rebuilt wholesale, so note where the selected peer
            // lands and restore it below — otherwise every beacon that
            // refreshes the roster would drop the open conversation.
            let mut selected_at = None;
            for (i, p) in st.peers.iter().enumerate() {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                row.add_css_class("lantern-peer-row");
                row.set_tooltip_text(Some(&format!("Drop a file here to send it to {}", p.name)));
                let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
                drop.set_types(&[gdk::FileList::static_type(), gio::File::static_type()]);
                {
                    let id = p.id;
                    let row_drop = Rc::clone(&row_drop);
                    drop.connect_drop(move |_, value, _, _| {
                        let paths = dropped_paths(value);
                        if paths.is_empty() {
                            return false;
                        }
                        if let Some(f) = row_drop.borrow().as_ref() {
                            f(id, paths);
                        }
                        true
                    });
                }
                row.add_controller(drop);
                row.set_margin_top(6);
                row.set_margin_bottom(6);
                row.set_margin_start(10);
                row.set_margin_end(8);
                row.append(&avatar(&p.name, &hex::encode(p.id), 38));

                let text_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
                text_col.set_hexpand(true);
                text_col.set_valign(gtk::Align::Center);
                let n = gtk::Label::new(None);
                n.set_halign(gtk::Align::Start);
                n.add_css_class("lantern-peer-name");
                n.set_ellipsize(gtk::pango::EllipsizeMode::End);
                // The tick means an out-of-band safety-word comparison
                // happened — never that the transport is merely encrypted.
                if backend.core.is_verified(&p.id) {
                    n.set_text(&format!("{} ✓", p.name));
                    n.set_tooltip_text(Some("Verified — safety words matched"));
                } else {
                    n.set_text(&p.name);
                }
                let where_ = if p.group.is_empty() {
                    p.host.clone()
                } else {
                    format!("{} · {}", p.group, p.host)
                };
                let sub = match (p.online, p.state) {
                    (false, _) => format!("{where_} · offline"),
                    (true, lantern_core::Presence::Away) => {
                        format!("{where_} · away")
                    }
                    (true, lantern_core::Presence::Dnd) => {
                        format!("{where_} · do not disturb")
                    }
                    (true, _) => where_,
                };
                let h = gtk::Label::new(Some(&sub));
                h.set_halign(gtk::Align::Start);
                h.add_css_class("dim-label");
                h.add_css_class("lantern-peer-sub");
                h.set_ellipsize(gtk::pango::EllipsizeMode::End);
                if !p.online {
                    row.set_opacity(0.5);
                }
                let dot = gtk::Label::new(Some("●"));
                dot.add_css_class("lantern-dot");
                dot.add_css_class(match (p.online, p.state) {
                    (false, _) => "lantern-dot-off",
                    (true, lantern_core::Presence::Away) => "lantern-dot-away",
                    (true, lantern_core::Presence::Dnd) => "lantern-dot-dnd",
                    (true, _) => "lantern-dot-on",
                });
                let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
                name_row.append(&dot);
                name_row.append(&n);
                text_col.append(&name_row);
                text_col.append(&h);
                row.append(&text_col);

                if let Some(count) = st.unread.get(&p.id).copied().filter(|c| *c > 0) {
                    let badge = gtk::Label::new(Some(&count.to_string()));
                    badge.add_css_class("lantern-unread");
                    badge.set_valign(gtk::Align::Center);
                    badge.set_tooltip_text(Some(&format!("{count} unread from {}", p.name)));
                    row.append(&badge);
                }

                peer_list.append(&row);
                if st.selected == Some(p.id) {
                    selected_at = Some(i as i32);
                }
            }
            drop(st);
            if let Some(i) = selected_at {
                if let Some(row) = peer_list.row_at_index(i) {
                    peer_list.select_row(Some(&row));
                }
            }
        }
    };

    // ---- selection ------------------------------------------------------
    {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let conv_title = conv_title.clone();
        let conv_sub = conv_sub.clone();
        let head_avatar = head_avatar.clone();
        let verify_btn = verify_btn.clone();
        let msg_box = msg_box.clone();
        let stack = stack.clone();
        let entry = entry.clone();
        let clear_btn = clear_btn.clone();
        let offline_note = offline_note.clone();
        let append_sealed = append_sealed.clone();
        let append_text = append_text.clone();
        let refresh_peers = refresh_peers.clone();
        let pin_to_bottom = pin_to_bottom.clone();
        let search_entry = search_entry.clone();
        let set_reply = set_reply.clone();

        let render_history = {
            let state = Rc::clone(&state);
            let backend = Rc::clone(&backend);
            let msg_box = msg_box.clone();
            let append_sealed = append_sealed.clone();
            let append_text = append_text.clone();
            let pin_to_bottom = pin_to_bottom.clone();
            move |peer_id: [u8; 32], peer_name: &str, msgs: &[lantern_core::StoredMessage]| {
                {
                    let mut st = state.borrow_mut();
                    st.msg_ticks.clear();
                    st.file_rows.clear();
                    st.last_sender = None;
                }
                while let Some(child) = msg_box.first_child() {
                    msg_box.remove(&child);
                }
                let by_id: HashMap<lantern_core::Uuid, &lantern_core::StoredMessage> =
                    msgs.iter().map(|m| (m.mid, m)).collect();
                let peer_hex = hex::encode(peer_id);
                for m in msgs {
                    let quote_owned = m.reply_to.and_then(|rid| by_id.get(&rid)).map(|orig| {
                        let qwho = if orig.outgoing {
                            backend.my_name.clone()
                        } else {
                            peer_name.to_string()
                        };
                        let qbody = if orig.sealed && !orig.outgoing {
                            "🔒 Sealed message".to_string()
                        } else {
                            orig.text.chars().take(90).collect()
                        };
                        (qwho, qbody)
                    });
                    let quote_ref = quote_owned
                        .as_ref()
                        .map(|(w, b)| (w.as_str(), b.as_str()));
                    if m.outgoing {
                        append_text(
                            true,
                            &backend.my_name,
                            "me-self",
                            m.ts,
                            Some(m.state),
                            &m.text,
                            Some(m.mid),
                            quote_ref,
                            false,
                        );
                    } else if m.sealed {
                        append_sealed(peer_name, &peer_hex, m.ts, m.mid, peer_id, false);
                    } else {
                        append_text(
                            false,
                            peer_name,
                            &peer_hex,
                            m.ts,
                            None,
                            &m.text,
                            Some(m.mid),
                            quote_ref,
                            false,
                        );
                    }
                }
                pin_to_bottom();
            }
        };

        peer_list.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let idx = row.index();
            let peer = {
                let mut st = state.borrow_mut();
                if !st.search_query.is_empty() {
                    if let Some(Some(pid)) = st.search_picks.get(idx as usize).copied() {
                        let target = st.peers.iter().find(|p| p.id == pid).cloned();
                        st.search_results.clear();
                        st.search_query.clear();
                        st.search_picks.clear();
                        st.last_roster_sig = None;
                        drop(st);
                        search_entry.set_text("");
                        target
                    } else {
                        None
                    }
                } else {
                    st.peers.get(idx as usize).cloned()
                }
            };
            let Some(peer) = peer else { return };
            let already_open = state.borrow().selected == Some(peer.id);
            if already_open {
                return;
            }
            set_reply(None);
            let (cached, my_gen) = {
                let mut st = state.borrow_mut();
                st.selected = Some(peer.id);
                st.unread.remove(&peer.id);
                st.file_rows.clear();
                st.msg_ticks.clear();
                st.last_sender = None;
                st.select_gen = st.select_gen.wrapping_add(1);
                (st.history_cache.get(&peer.id).cloned(), st.select_gen)
            };
            glib::idle_add_local_once(refresh_peers.clone());

            conv_title.set_text(&peer.name);
            conv_sub.set_text(&format!("{} · {}", peer.host, peer.addr));
            if peer.online {
                offline_note.set_visible(false);
            } else {
                offline_note.set_text(&format!(
                    "{} is offline — messages queue and deliver automatically when they reconnect.",
                    peer.name
                ));
                offline_note.set_visible(true);
            }
            while let Some(c) = head_avatar.first_child() {
                head_avatar.remove(&c);
            }
            head_avatar.append(&avatar(&peer.name, &hex::encode(peer.id), 32));

            let verified = backend.core.is_verified(&peer.id);
            verify_btn.set_label(if verified { "Verified ✓" } else { "Verify identity" });
            verify_btn.set_sensitive(true);
            clear_btn.set_sensitive(true);
            entry.set_placeholder_text(Some(&format!(
                "Message {}…  (or drop files here)",
                peer.name
            )));
            stack.set_visible_child_name("messages");

            if let Some(ref msgs) = cached {
                render_history(peer.id, &peer.name, msgs);
            } else {
                while let Some(child) = msg_box.first_child() {
                    msg_box.remove(&child);
                }
            }

            let core = Arc::clone(&backend.core);
            let (tx, rx) = async_channel::bounded::<Vec<lantern_core::StoredMessage>>(1);
            let pid = peer.id;
            backend.rt.spawn(async move {
                core.mark_read(&pid);
                let _ = tx.send(core.history(&pid, 150)).await;
            });
            let state = Rc::clone(&state);
            let render_history = render_history.clone();
            let pname = peer.name.clone();
            glib::MainContext::default().spawn_local(async move {
                let Ok(fresh) = rx.recv().await else { return };
                let changed = {
                    let mut st = state.borrow_mut();
                    let matches_cache = st.history_cache.get(&pid) == Some(&fresh);
                    st.history_cache.insert(pid, fresh.clone());
                    st.selected == Some(pid)
                        && st.select_gen == my_gen
                        && (cached.is_none() || !matches_cache)
                };
                if changed {
                    render_history(pid, &pname, &fresh);
                }
            });
        });
    }

    // ---- send message ---------------------------------------------------
    {
        let entry = entry.clone();
        let send_btn = send_btn.clone();
        entry.connect_changed(move |e| {
            send_btn.set_sensitive(!e.text().trim().is_empty());
        });
    }
    let do_send = {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let entry = entry.clone();
        let seal_btn = seal_btn.clone();
        let append_text = append_text.clone();
        let flash = flash.clone();
        let pin_to_bottom = pin_to_bottom.clone();
        let set_reply = set_reply.clone();
        move || {
            let text = entry.text().to_string();
            let text = text.trim().to_string();
            if text.is_empty() {
                return;
            }
            let Some(peer) = state.borrow().selected else {
                return;
            };
            let reply = state.borrow_mut().reply_to.take();
            set_reply(None);
            entry.set_text("");
            let sealed = seal_btn.is_active();
            seal_btn.set_active(false); // one seal per press, like ipmsg
            let now = glib::real_time() as u64 / 1000;
            let tick_lbl = append_text(
                true,
                &backend.my_name,
                "me-self",
                now,
                Some(0),
                &if sealed { format!("🔒 {text}") } else { text.clone() },
                None,
                reply.as_ref().map(|(_, who, ex)| (who.as_str(), ex.as_str())),
                true,
            );
            pin_to_bottom();
            let core = Arc::clone(&backend.core);
            let reply_mid = reply.map(|(mid, _, _)| mid);
            let (tx, rx) = async_channel::bounded::<Result<lantern_core::Uuid, String>>(1);
            let text_for_cache = text.clone();
            backend.rt.spawn(async move {
                let r = if sealed {
                    core.send_sealed_reply(peer, &text, reply_mid).await
                } else {
                    core.send_reply(peer, &text, reply_mid).await
                }
                .map_err(|e| e.to_string());
                let _ = tx.send(r).await;
            });
            let flash = flash.clone();
            let state = Rc::clone(&state);
            glib::MainContext::default().spawn_local(async move {
                match rx.recv().await {
                    Ok(Ok(mid)) => {
                        let mut st = state.borrow_mut();
                        if let Some(cached) = st.history_cache.get_mut(&peer) {
                            cached.push(lantern_core::StoredMessage {
                                mid,
                                peer_id: peer,
                                outgoing: true,
                                ts: now,
                                text: text_for_cache,
                                state: 0,
                                reply_to: reply_mid,
                                sealed,
                            });
                        }
                        let early = st.early_acks.remove(&mid);
                        if let Some(tick) = tick_lbl {
                            if let Some(ack) = early {
                                tick.set_text(if ack >= 2 { "✓✓ opened" } else { "✓✓" });
                                tick.set_tooltip_text(Some(if ack >= 2 {
                                    "Opened"
                                } else {
                                    "Delivered"
                                }));
                            }
                            st.msg_ticks.insert(mid, tick);
                        }
                    }
                    Ok(Err(err)) => flash(&format!("Message didn't send — {err}")),
                    Err(_) => {}
                }
            });
        }
    };
    {
        let do_send = do_send.clone();
        entry.connect_activate(move |_| do_send());
    }

    {
        let do_send = do_send.clone();
        send_btn.connect_clicked(move |_| do_send());
    }

    // ---- send file ------------------------------------------------------
    // One path in, one transfer out. The paperclip and the drop target both
    // go through here so a dropped file behaves exactly like a picked one.
    let send_path = {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let append_file = append_file.clone();
        let append_picture = append_picture.clone();
        let flash = flash.clone();
        move |path: std::path::PathBuf| {
            let path_ui = path.clone();
            let Some(peer) = state.borrow().selected else {
                return;
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            // Fire and let events update the card (keyed by xid); we don't
            // know the xid until send_file returns, so the card is appended
            // once a oneshot hands it back.
            let core = Arc::clone(&backend.core);
            let (tx, rx) = async_channel::bounded::<Result<String, String>>(1);
            backend.rt.spawn(async move {
                let r = core
                    .send_file(peer, &path)
                    .await
                    .map(|x| x.to_string())
                    .map_err(|e| e.to_string());
                let _ = tx.send(r).await;
            });
            let append_file = append_file.clone();
            let append_picture = append_picture.clone();
            let flash = flash.clone();
            let pin_to_bottom = pin_to_bottom.clone();
            let my_name = backend.my_name.clone();
            glib::MainContext::default().spawn_local(async move {
                match rx.recv().await {
                    Ok(Ok(xid)) => {
                        let now = glib::real_time() as u64 / 1000;
                        append_file(
                            true, &my_name, "me-self", now, &xid, &name, size, "sending…", true,
                        );
                        if is_image(&path_ui) {
                            append_picture(true, &my_name, "me-self", now, &path_ui, true);
                        }
                        pin_to_bottom();
                    }
                    Ok(Err(e)) => flash(&format!("Couldn't send {name} — {e}")),
                    Err(_) => {}
                }
            });
        }
    };

    {
        let state = Rc::clone(&state);
        let window_weak = window.downgrade();
        let send_path = send_path.clone();
        attach_btn.connect_clicked(move |_| {
            if state.borrow().selected.is_none() {
                return;
            }
            let Some(window) = window_weak.upgrade() else {
                return;
            };
            let dialog = gtk::FileDialog::new();
            let send_path = send_path.clone();
            dialog.open(Some(&window), None::<&gio::Cancellable>, move |result| {
                let Ok(file) = result else { return };
                let Some(path) = file.path() else { return };
                send_path(path);
            });
        });
    }

    {
        let send_path = send_path.clone();
        let backend = Rc::clone(&backend);
        let set_reply = set_reply.clone();
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        key.connect_key_pressed(move |_, keyval, _, modifier| {
            if keyval == gdk::Key::Escape {
                set_reply(None);
                return glib::Propagation::Proceed;
            }
            if keyval != gdk::Key::v || !modifier.contains(gdk::ModifierType::CONTROL_MASK) {
                return glib::Propagation::Proceed;
            }
            let Some(display) = gdk::Display::default() else {
                return glib::Propagation::Proceed;
            };
            let clipboard = display.clipboard();
            // Only claim the paste when it is an image; text falls through
            // to the entry's own handler.
            if !clipboard.formats().contains_type(gdk::Texture::static_type()) {
                return glib::Propagation::Proceed;
            }
            let dir = backend.data_dir.join("outbox");
            let send_path = send_path.clone();
            clipboard.read_texture_async(None::<&gio::Cancellable>, move |res| {
                let Ok(Some(texture)) = res else { return };
                let _ = std::fs::create_dir_all(&dir);
                let file = dir.join(format!("pasted-{}.png", glib::real_time()));
                if texture.save_to_png(&file).is_ok() {
                    send_path(file);
                }
            });
            glib::Propagation::Stop
        });
        entry.add_controller(key);
    }

    // ---- drop files onto the conversation --------------------------------
    // The whole conversation pane takes the drop — header, messages and the
    // message box — and in the capture phase, so it gets a file before the
    // entry does. Attached to the message list alone, a file dropped on the
    // entry (where the cursor already is, so where people drop) was taken
    // by the entry's own text drop and typed in as a URI.
    {
        let state = Rc::clone(&state);
        let send_path = send_path.clone();
        let flash = flash.clone();
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.set_types(&[gdk::FileList::static_type(), gio::File::static_type()]);
        drop.set_propagation_phase(gtk::PropagationPhase::Capture);

        let hint_enter = drop_hint.clone();
        let state_enter = Rc::clone(&state);
        drop.connect_enter(move |_, _, _| {
            let st = state_enter.borrow();
            let who = st
                .selected
                .and_then(|id| st.peers.iter().find(|p| p.id == id))
                .map(|p| (p.name.clone(), p.online));
            hint_enter.set_text(&match who {
                Some((name, true)) => format!(
                    "Drop to send to {name}\nStraight to their machine, encrypted."
                ),
                Some((name, false)) => format!(
                    "Drop to send to {name}\n{name} is offline — nothing can be sent right now."
                ),
                None => "Pick someone first\nOr drop the file onto a person in the sidebar.".into(),
            });
            hint_enter.set_visible(true);
            gdk::DragAction::COPY
        });
        let hint_leave = drop_hint.clone();
        drop.connect_leave(move |_| hint_leave.set_visible(false));

        let hint_drop = drop_hint.clone();
        drop.connect_drop(move |_, value, _, _| {
            hint_drop.set_visible(false);
            if state.borrow().selected.is_none() {
                flash("Pick a person first, then drop the file — or drop it onto them in the sidebar.");
                return false;
            }
            let paths = dropped_paths(value);
            if paths.is_empty() {
                return false;
            }
            for path in paths {
                send_path(path);
            }
            true
        });
        right.add_controller(drop);
    }

    // ---- drop files onto a person ----------------------------------------
    {
        let state = Rc::clone(&state);
        let peer_list = peer_list.clone();
        let send_path = send_path.clone();
        *row_drop.borrow_mut() = Some(Rc::new(move |peer: [u8; 32], paths: Vec<std::path::PathBuf>| {
            // Open their conversation first: the send path sends to whoever
            // is open, and the card belongs on screen where it can be seen.
            let idx = state.borrow().peers.iter().position(|p| p.id == peer);
            if let Some(row) = idx.and_then(|i| peer_list.row_at_index(i as i32)) {
                peer_list.select_row(Some(&row));
            }
            for path in paths {
                send_path(path);
            }
        }));
    }

    // ---- check for updates ----------------------------------------------
    //
    // The app still opens no socket off the local link. It runs
    // `lantern-update`, the same tool a person can run in a terminal, and
    // shows its output — the network access lives in that separate,
    // auditable process, not in a messenger that is otherwise LAN-only.
    //
    // Everything here is off the UI thread and on a hard timeout. An update
    // check that blocks the main loop is how a "check for updates" sheet
    // ends up frozen with a spinner: a synchronous request on the UI thread
    // holds the loop until the socket times out, often a minute or more, and
    // the whole app appears hung.
    {
        let backend = Rc::clone(&backend);
        let window_weak = window.downgrade();
        let app_for_update = app.clone();
        update_btn.connect_clicked(move |btn| {
            let Some(window) = window_weak.upgrade() else {
                return;
            };
            btn.set_sensitive(false);

            let dlg = gtk::Window::builder()
                .transient_for(&window)
                .modal(true)
                .title("Check for updates")
                .default_width(560)
                .build();
            let v = gtk::Box::new(gtk::Orientation::Vertical, 12);
            v.set_margin_top(18);
            v.set_margin_bottom(18);
            v.set_margin_start(18);
            v.set_margin_end(18);
            let spinner_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let spinner = gtk::Spinner::new();
            spinner.start();
            let status = gtk::Label::new(Some("Asking GitHub what's new…"));
            status.set_xalign(0.0);
            spinner_row.append(&spinner);
            spinner_row.append(&status);
            let output = gtk::Label::new(None);
            output.set_xalign(0.0);
            output.set_wrap(true);
            output.set_selectable(true);
            output.add_css_class("monospace");
            output.add_css_class("lantern-filecard");
            output.set_visible(false);
            let apply = gtk::Button::with_label("Update and reinstall");
            apply.add_css_class("suggested-action");
            apply.set_visible(false);
            let close = gtk::Button::with_label("Close");
            let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            btns.set_halign(gtk::Align::End);
            btns.append(&close);
            btns.append(&apply);
            v.append(&spinner_row);
            v.append(&output);
            v.append(&btns);
            dlg.set_child(Some(&v));

            let dlg_close = dlg.downgrade();
            close.connect_clicked(move |_| {
                if let Some(d) = dlg_close.upgrade() {
                    d.close();
                }
            });
            // Re-enable the toolbar button whenever the dialog goes away, so
            // closing mid-check does not leave it stuck insensitive.
            {
                let btn = btn.clone();
                dlg.connect_close_request(move |_| {
                    btn.set_sensitive(true);
                    glib::Propagation::Proceed
                });
            }
            dlg.present();

            let (tx, rx) = async_channel::bounded::<lantern_core::update::UpdateCheck>(1);
            backend.rt.spawn(async move {
                let _ = tx.send(lantern_core::update::check().await).await;
            });

            let spinner = spinner.clone();
            let status = status.clone();
            let output = output.clone();
            let apply = apply.clone();
            let backend2 = Rc::clone(&backend);
            let app_for_update = app_for_update.clone();
            glib::MainContext::default().spawn_local(async move {
                let Ok(check) = rx.recv().await else { return };
                spinner.stop();
                spinner.set_visible(false);
                status.set_text(&check.summary());
                if !check.commits.is_empty() {
                    output.set_text(&check.commits.join("\n"));
                    output.set_visible(true);
                }
                if !check.can_update() {
                    return;
                }
                apply.set_visible(true);

                let status2 = status.clone();
                let output2 = output.clone();
                apply.connect_clicked(move |apply| {
                    apply.set_sensitive(false);
                    status2.set_text("Starting updater…");
                    let data_dir = backend2.data_dir.clone();
                    let (tx, rx) = async_channel::bounded::<Result<(), String>>(1);
                    backend2.rt.spawn(async move {
                        let _ = tx.send(lantern_core::update::start(&data_dir)).await;
                    });
                    let status3 = status2.clone();
                    let output3 = output2.clone();
                    let apply_btn = apply.clone();
                    let app_quit = app_for_update.clone();
                    let data_dir = backend2.data_dir.clone();
                    glib::MainContext::default().spawn_local(async move {
                        let Ok(started) = rx.recv().await else { return };
                        if let Err(e) = started {
                            apply_btn.set_sensitive(true);
                            status3.set_text("Could not start the update.");
                            output3.set_text(&e);
                            output3.set_visible(true);
                            return;
                        }
                        status3.set_text("Updating… Closing Lantern to rebuild and reopen.");
                        // Quit promptly so `packaging/update.sh --handoff` doesn't stall
                        // waiting for this binary, then let it relaunch cleanly.
                        glib::timeout_add_seconds_local_once(1, move || app_quit.quit());
                        let _ = data_dir;
                    });
                });
            });
        });
    }

    // ---- refresh --------------------------------------------------------
    {
        let backend = Rc::clone(&backend);
        let flash = flash.clone();
        refresh_btn.connect_clicked(move |btn| {
            let core = Arc::clone(&backend.core);
            backend.rt.spawn(async move {
                core.refresh().await;
            });
            flash("Asked everyone on this network to check in…");
            // Replies arrive over the network, not on a schedule we control,
            // so the button goes quiet briefly rather than pretending to know
            // when the answers are all in.
            btn.set_sensitive(false);
            let btn = btn.clone();
            glib::timeout_add_seconds_local_once(2, move || btn.set_sensitive(true));
        });
    }

    {
        let refresh_btn = refresh_btn.clone();
        ph_again.connect_clicked(move |_| refresh_btn.emit_clicked());
    }

    // ---- clear conversation ---------------------------------------------
    // Local only. The wording says so plainly: a "clear" that quietly leaves
    // the other side's copy intact, while looking like a recall, is the kind
    // of thing someone makes a real decision on.
    {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let window_weak = window.downgrade();
        let msg_box = msg_box.clone();
        let flash = flash.clone();
        clear_btn.connect_clicked(move |_| {
            let Some(peer) = state.borrow().selected else {
                return;
            };
            let Some(window) = window_weak.upgrade() else {
                return;
            };
            let peer_name = {
                let st = state.borrow();
                st.peers
                    .iter()
                    .find(|p| p.id == peer)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "this peer".into())
            };
            let dialog = gtk::AlertDialog::builder()
                .modal(true)
                .message(format!("Clear your conversation with {peer_name}?"))
                .detail(
                    "This deletes your copy of these messages and cannot be \
                     undone.\n\nIt does not remove anything from their \
                     machine — they keep their copy, and they are not told.",
                )
                .buttons(["Cancel", "Clear"])
                .cancel_button(0)
                .default_button(0)
                .build();

            let backend = Rc::clone(&backend);
            let state = Rc::clone(&state);
            let msg_box = msg_box.clone();
            let flash = flash.clone();
            let set_reply = set_reply.clone();
            dialog.choose(Some(&window), None::<&gio::Cancellable>, move |answer| {
                if answer != Ok(1) {
                    return;
                }
                set_reply(None);
                {
                    let mut st = state.borrow_mut();
                    st.file_rows.clear();
                    st.msg_ticks.clear();
                    st.unread.remove(&peer);
                    st.history_cache.insert(peer, Vec::new());
                    st.last_sender = None;
                }
                while let Some(child) = msg_box.first_child() {
                    msg_box.remove(&child);
                }
                let core = Arc::clone(&backend.core);
                let (tx, rx) = async_channel::bounded::<usize>(1);
                backend.rt.spawn(async move {
                    let _ = tx.send(core.clear_history(&peer)).await;
                });
                let flash = flash.clone();
                glib::MainContext::default().spawn_local(async move {
                    let Ok(n) = rx.recv().await else { return };
                    flash(&match n {
                        0 => "Nothing to clear.".to_string(),
                        1 => "Cleared 1 message from this machine.".to_string(),
                        n => format!("Cleared {n} messages from this machine."),
                    });
                });
            });
        });
    }

    // ---- verify dialog --------------------------------------------------
    {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let window_weak = window.downgrade();
        let refresh_peers = refresh_peers.clone();
        let verify_btn2 = verify_btn.clone();
        verify_btn.connect_clicked(move |_| {
            let Some(peer) = state.borrow().selected else {
                return;
            };
            let Some(window) = window_weak.upgrade() else {
                return;
            };
            let peer_name = {
                let st = state.borrow();
                st.peers
                    .iter()
                    .find(|p| p.id == peer)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "identity".into())
            };
            let dlg = gtk::Window::builder()
                .transient_for(&window)
                .modal(true)
                .title("Verify identity")
                .default_width(430)
                .build();
            let v = gtk::Box::new(gtk::Orientation::Vertical, 12);
            v.set_margin_top(18);
            v.set_margin_bottom(18);
            v.set_margin_start(18);
            v.set_margin_end(18);
            let heading = gtk::Label::new(Some(&format!("Verify {peer_name}")));
            heading.add_css_class("title-3");
            heading.set_halign(gtk::Align::Start);
            let info = gtk::Label::new(Some(&format!(
                "Read these words aloud to each other. If they match what \
                 {peer_name} sees for themselves, this connection cannot be \
                 an impostor's."
            )));
            info.set_wrap(true);
            info.set_xalign(0.0);
            info.add_css_class("dim-label");

            // Numbered, two columns, monospaced — same shape as the macOS
            // sheet, so two people reading to each other stay in step.
            let grid = gtk::Grid::new();
            grid.set_row_spacing(6);
            grid.set_column_spacing(18);
            grid.add_css_class("lantern-filecard");
            let words = Core::words_for(&peer);
            for (i, w) in words.iter().enumerate() {
                let lbl = gtk::Label::new(Some(&format!("{}  {w}", i + 1)));
                lbl.set_halign(gtk::Align::Start);
                lbl.add_css_class("monospace");
                grid.attach(&lbl, (i % 2) as i32, (i / 2) as i32, 1, 1);
            }

            let trust = gtk::Button::with_label("They match — mark verified");
            trust.add_css_class("suggested-action");
            let close = gtk::Button::with_label("Close");
            let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            btns.set_halign(gtk::Align::End);
            btns.append(&close);
            btns.append(&trust);

            v.append(&heading);
            v.append(&info);
            v.append(&grid);
            v.append(&btns);
            dlg.set_child(Some(&v));

            let dlg_close = dlg.downgrade();
            close.connect_clicked(move |_| {
                if let Some(d) = dlg_close.upgrade() {
                    d.close();
                }
            });

            let backend2 = Rc::clone(&backend);
            let dlg_weak = dlg.downgrade();
            let refresh_peers = refresh_peers.clone();
            let verify_btn2 = verify_btn2.clone();
            trust.connect_clicked(move |_| {
                backend2.core.set_verified(&peer, true);
                verify_btn2.set_label("Verified ✓");
                refresh_peers();
                if let Some(d) = dlg_weak.upgrade() {
                    d.close();
                }
            });
            dlg.present();
        });
    }

    // ---- core events → UI ----------------------------------------------
    {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let refresh_peers = refresh_peers.clone();
        let search_gen = Rc::new(std::cell::Cell::new(0u64));
        search_entry.connect_search_changed(move |e| {
            let q = e.text().to_string();
            let trimmed = q.trim().to_string();
            let gen = search_gen.get().wrapping_add(1);
            search_gen.set(gen);
            if trimmed.is_empty() {
                let mut st = state.borrow_mut();
                st.search_query.clear();
                st.search_results.clear();
                st.search_picks.clear();
                st.last_roster_sig = None;
                drop(st);
                refresh_peers();
                return;
            }
            {
                let mut st = state.borrow_mut();
                st.search_query = trimmed.clone();
                st.last_roster_sig = None;
            }
            // Instant 0ms local contact match, then debounced FTS5 off main thread.
            refresh_peers();
            let core = Arc::clone(&backend.core);
            let rt = backend.rt.clone();
            let search_gen = Rc::clone(&search_gen);
            let state = Rc::clone(&state);
            let refresh_peers = refresh_peers.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(140), move || {
                if search_gen.get() != gen {
                    return;
                }
                let (tx, rx) = async_channel::bounded(1);
                rt.spawn(async move {
                    let _ = tx.send(core.search(&trimmed, 50)).await;
                });
                glib::MainContext::default().spawn_local(async move {
                    let Ok(hits) = rx.recv().await else { return };
                    if search_gen.get() != gen {
                        return;
                    }
                    state.borrow_mut().search_results = hits;
                    refresh_peers();
                });
            });
        });
    }

    // Beacons refused, or no network: say so where the empty roster is.
    let show_link = {
        let link_note = link_note.clone();
        move |status: lantern_core::LinkStatus, detail: Option<String>| match status {
            lantern_core::LinkStatus::Ok => link_note.set_visible(false),
            lantern_core::LinkStatus::NoNetwork => {
                link_note.set_markup(
                    "<b>Not connected to a network</b>\n\
                     People appear as soon as Wi-Fi or Ethernet is back.",
                );
                link_note.set_tooltip_text(None);
                link_note.set_visible(true);
            }
            lantern_core::LinkStatus::Blocked => {
                link_note.set_markup(if cfg!(target_os = "macos") {
                    "<b>macOS is blocking Lantern</b>\n\
                     Nobody here can see you, and you can't see them. Allow Lantern \
                     under Privacy &amp; Security → Local Network; it reconnects by itself."
                } else {
                    "<b>This machine is refusing Lantern's network traffic</b>\n\
                     Nobody here can see you, and you can't see them. A firewall rule is \
                     the usual cause — allow UDP port 3939. Lantern reconnects by itself."
                });
                link_note.set_tooltip_text(
                    detail.map(|d| format!("The system said: {d}")).as_deref(),
                );
                link_note.set_visible(true);
            }
        }
    };
    {
        let (status, detail) = backend.core.link_status();
        show_link(status, detail);
    }

    // Badges come from the store, so three unread messages are still three
    // unread messages after a restart — they used to live and die with RAM.
    {
        let mut st = state.borrow_mut();
        for (peer, n) in backend.core.unread_counts() {
            st.unread.insert(peer, n);
        }
    }

    // Roster poll: beacons only ever say "here" — nobody sends a beacon to
    // say they vanished. Every 30 s ask the core, whose online flag is
    // derived from beacon age, and let rows go grey.
    {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let refresh_peers = refresh_peers.clone();
        let offline_note = offline_note.clone();
        glib::timeout_add_seconds_local(30, move || {
            let core = Arc::clone(&backend.core);
            let (tx, rx) = async_channel::bounded(1);
            backend.rt.spawn(async move {
                let _ = tx.send(core.peers().await).await;
            });
            let state = Rc::clone(&state);
            let refresh_peers = refresh_peers.clone();
            let offline_note = offline_note.clone();
            glib::MainContext::default().spawn_local(async move {
                let Ok(live) = rx.recv().await else { return };
                let selected_status = {
                    let mut st = state.borrow_mut();
                    for p in st.peers.iter_mut() {
                        if let Some(v) = live.iter().find(|v| v.id == p.id) {
                            p.online = v.online;
                            p.state = v.state;
                        }
                    }
                    st.selected.and_then(|sel| {
                        st.peers
                            .iter()
                            .find(|p| p.id == sel)
                            .map(|p| (p.online, p.name.clone()))
                    })
                };
                if let Some((online, name)) = selected_status {
                    if online {
                        offline_note.set_visible(false);
                    } else {
                        offline_note.set_text(&format!(
                            "{name} is offline — messages queue and deliver automatically when they reconnect."
                        ));
                        offline_note.set_visible(true);
                    }
                }
                refresh_peers();
            });
            glib::ControlFlow::Continue
        });
    }

    if let Some(rx) = event_rx {
        let state = Rc::clone(&state);
        let backend = Rc::clone(&backend);
        let refresh_peers = refresh_peers.clone();
        let append_text = append_text.clone();
        let append_file = append_file.clone();
        let append_sealed = append_sealed.clone();
        let append_picture = append_picture.clone();
        let set_file_state = set_file_state.clone();
        let set_file_progress = set_file_progress.clone();
        let show_link = show_link.clone();
        let offline_note = offline_note.clone();
        let app = app.clone();
        let window = window.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Ok(ev) = rx.recv().await {
                match ev {
                    CoreEvent::PeerSeen { id, name, host, addr, state: pstate, group, .. } => {
                        let is_selected = {
                            let mut st = state.borrow_mut();
                            if let Some(p) = st.peers.iter_mut().find(|p| p.id == id) {
                                p.name = name;
                                p.host = host;
                                p.addr = addr.to_string();
                                p.state = pstate;
                                p.online = true;
                                p.group = group;
                            } else {
                                st.peers.push(PeerRow {
                                    id,
                                    name,
                                    host,
                                    addr: addr.to_string(),
                                    state: pstate,
                                    online: true,
                                    group,
                                });
                            }
                            st.peers.sort_by(|a, b| {
                                (a.group.is_empty(), &a.group, &a.name)
                                    .cmp(&(b.group.is_empty(), &b.group, &b.name))
                            });
                            st.selected == Some(id)
                        };
                        if is_selected {
                            offline_note.set_visible(false);
                        }
                        refresh_peers();
                    }
                    CoreEvent::FileOfferPending { peer_name, xid, name, size, .. } => {
                        // A stranger's file over the cap: nothing has been
                        // fetched. Ask, in words that say who and how big.
                        let dialog = gtk::AlertDialog::builder()
                            .modal(true)
                            .message(format!(
                                "{peer_name} wants to send you \"{name}\" ({})",
                                fmt_size(size)
                            ))
                            .detail(
                                "They are not verified. Accept only if you \
                                 expected this — nothing downloads until you \
                                 say so.",
                            )
                            .buttons(["Decline", "Accept"])
                            .cancel_button(0)
                            .default_button(0)
                            .build();
                        let backend = Rc::clone(&backend);
                        dialog.choose(
                            gtk::Window::NONE,
                            None::<&gio::Cancellable>,
                            move |answer| {
                                let core = Arc::clone(&backend.core);
                                backend.rt.spawn(async move {
                                    if answer == Ok(1) {
                                        let _ = core.accept_file(xid).await;
                                    } else {
                                        core.decline_file(xid).await;
                                    }
                                });
                            },
                        );
                    }
                    CoreEvent::MessageReceived { peer, peer_name, text, ts, mid, reply_to, sealed } => {
                        let (open, quote_owned, dnd) = {
                            let mut st = state.borrow_mut();
                            let open = st.selected == Some(peer);
                            let q = if open {
                                reply_to.and_then(|rid| {
                                    st.history_cache.get(&peer).and_then(|msgs| {
                                        msgs.iter().find(|m| m.mid == rid).map(|orig| {
                                            let w = if orig.outgoing {
                                                backend.my_name.clone()
                                            } else {
                                                peer_name.clone()
                                            };
                                            let b: String = if orig.sealed && !orig.outgoing {
                                                "🔒 Sealed message".into()
                                            } else {
                                                orig.text.chars().take(90).collect()
                                            };
                                            (w, b)
                                        })
                                    })
                                })
                            } else {
                                None
                            };
                            if let Some(cached) = st.history_cache.get_mut(&peer) {
                                cached.push(lantern_core::StoredMessage {
                                    mid,
                                    peer_id: peer,
                                    outgoing: false,
                                    ts,
                                    text: text.clone(),
                                    state: 1,
                                    reply_to,
                                    sealed,
                                });
                            }
                            (open, q, st.dnd)
                        };
                        if open {
                            offline_note.set_visible(false);
                            let core = Arc::clone(&backend.core);
                            backend.rt.spawn(async move {
                                core.mark_read(&peer);
                            });
                            if sealed {
                                append_sealed(&peer_name, &hex::encode(peer), ts, mid, peer, true);
                            } else {
                                append_text(
                                    false,
                                    &peer_name,
                                    &hex::encode(peer),
                                    ts,
                                    None,
                                    &text,
                                    Some(mid),
                                    quote_owned.as_ref().map(|(w, b)| (w.as_str(), b.as_str())),
                                    true,
                                );
                            }
                        } else {
                            *state.borrow_mut().unread.entry(peer).or_insert(0) += 1;
                            refresh_peers();
                            if !window.is_active() && !dnd {
                                let n = gio::Notification::new(&peer_name);
                                n.set_body(Some(if sealed {
                                    "sent a sealed message"
                                } else {
                                    &text
                                }));
                                app.send_notification(Some("lantern-message"), &n);
                            }
                        }
                    }
                    CoreEvent::MessageDelivered { mid } => {
                        let mut st = state.borrow_mut();
                        if let Some(tick) = st.msg_ticks.get(&mid).cloned() {
                            tick.set_text("✓✓");
                            tick.set_tooltip_text(Some("Delivered"));
                        } else {
                            st.early_acks.entry(mid).or_insert(1);
                        }
                        for msgs in st.history_cache.values_mut() {
                            if let Some(m) = msgs.iter_mut().find(|m| m.mid == mid) {
                                m.state = m.state.max(1);
                                break;
                            }
                        }
                    }
                    CoreEvent::MessageOpened { mid } => {
                        let mut st = state.borrow_mut();
                        if let Some(tick) = st.msg_ticks.get(&mid).cloned() {
                            tick.set_text("✓✓ opened");
                            tick.set_tooltip_text(Some("Opened"));
                        } else {
                            st.early_acks.insert(mid, 2);
                        }
                        for msgs in st.history_cache.values_mut() {
                            if let Some(m) = msgs.iter_mut().find(|m| m.mid == mid) {
                                m.state = m.state.max(2);
                                break;
                            }
                        }
                    }
                    CoreEvent::FileOffered { peer, peer_name, xid, name, size } => {
                        let open = state.borrow().selected == Some(peer);
                        if open {
                            let now = glib::real_time() as u64 / 1000;
                            append_file(
                                false,
                                &peer_name,
                                &hex::encode(peer),
                                now,
                                &xid.to_string(),
                                &name,
                                size,
                                "receiving…",
                                true,
                            );
                        } else {
                            *state.borrow_mut().unread.entry(peer).or_insert(0) += 1;
                            refresh_peers();
                        }
                    }
                    CoreEvent::FileReceived { xid, path, peer, .. } => {
                        if is_image(&path) {
                            let who = state
                                .borrow()
                                .peers
                                .iter()
                                .find(|p| p.id == peer)
                                .map(|p| p.name.clone())
                                .unwrap_or_else(|| "them".into());
                            let now = glib::real_time() as u64 / 1000;
                            append_picture(false, &who, &hex::encode(peer), now, &path, true);
                        }
                        // Report where it actually went, rather than a
                        // literal that goes stale the moment the download
                        // directory is configurable.
                        let dir = path
                            .parent()
                            .map(abbreviate_home)
                            .unwrap_or_else(|| "the download folder".into());
                        set_file_state(
                            &xid.to_string(),
                            &format!("saved to {dir}"),
                            "document-save-symbolic",
                        );
                    }
                    CoreEvent::TransferProgress { xid, bytes, total, bps, eta_s, .. } => {
                        set_file_progress(&xid.to_string(), bytes, total, bps, eta_s);
                    }
                    CoreEvent::ChunksSent { xid, sent, total } => {
                        if sent < total {
                            set_file_state(
                                &xid.to_string(),
                                &format!("resume — only {sent} of {total} chunks needed"),
                                "document-send-symbolic",
                            );
                        }
                    }
                    CoreEvent::FileSent { xid, ok, err } => {
                        if ok {
                            set_file_state(
                                &xid.to_string(),
                                "delivered & verified",
                                "emblem-ok-symbolic",
                            );
                        } else {
                            set_file_state(
                                &xid.to_string(),
                                &err.unwrap_or_else(|| "failed".into()),
                                "dialog-error-symbolic",
                            );
                        }
                    }
                    CoreEvent::LinkChanged { status, detail } => show_link(status, detail),
                    CoreEvent::TrustWarning { detail, .. } => {
                        let now = glib::real_time() as u64 / 1000;
                        append_text(
                            false,
                            "⚠ Trust warning",
                            "warn",
                            now,
                            None,
                            &detail,
                            None,
                            None,
                            true,
                        );
                    }
                    _ => {}
                }
            }
        });
    }

    window.set_icon_name(Some("lantern"));

    // ipmsg's "popups arrive with no window open" is nothing but a resident
    // process. Same here: closing the window hides it, the engine keeps
    // receiving, notifications keep firing, and clicking the launcher brings
    // the window back (see connect_activate). The hold() keeps GTK's main
    // loop alive with zero visible windows; Quit is the app menu's job.
    let hold = app.hold();
    window.connect_close_request(move |w| {
        let _ = &hold;
        w.set_visible(false);
        glib::Propagation::Stop
    });

    // Started by the autostart entry at login: stay in the background until
    // a message or a launcher click warrants a window.
    let start_hidden = std::env::var("LANTERN_START_HIDDEN")
        .map(|v| matches!(v.trim(), "1" | "true"))
        .unwrap_or(false);
    if !start_hidden {
        window.present();
    }
    window
}
