//! Achievement pop-ups over a running game (Settings > Running games).
//!
//! The watcher (`achievements.rs`) already notices an unlock every couple of
//! seconds; this puts it where the player is looking instead of in a system
//! notification they only find after Alt+Tab. A small borderless, transparent
//! window of its own sits in the top-right corner of the monitor the game is
//! on, is click-through and never takes focus (`WS_EX_NOACTIVATE`, shown
//! without activating), so the game keeps every key and click. Like the
//! Kryoto Overlay (`companion.rs`) it shows over windowed and borderless games
//! and never over exclusive fullscreen, which only the game itself can draw.
//!
//! The page is the shell's own (`src/overlay/AchievementOverlay.tsx`, routed
//! by label in `src/main.tsx`). This side owns the queue and the timing: one
//! card at a time for five seconds, the next in line after it, and when many
//! unlocks land at once the ones past `WAIT` are summed up in one last card.
//! A card pauses (and the window hides) while its game is not in front, and
//! everything for a game is dropped once it stops running. A card that is
//! shown here tells the watcher so, and the watcher's `notify` carries
//! `overlay: true` so the launcher skips its own system notification.
//!
//! Windows only for now: the no-activate, click-through pop-up needs Win32
//! window styles. Elsewhere [`unlocked`] says no and the old notification
//! stays, as does a Windows PC with the setting off.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Manager, Runtime};

pub const LABEL: &str = "achievement-overlay";

/// How long one card stays up.
pub const SHOW: Duration = Duration::from_millis(5000);
/// Hand-off for the page's fade-out before the window is hidden or swapped.
const LEAVE: Duration = Duration::from_millis(280);
/// A card resumed after its game came back in front shows at least this long.
const RESUME_MIN: Duration = Duration::from_millis(900);
/// How many unlocks can wait their turn; the rest become one sum card.
pub const WAIT: usize = 4;
/// The presenter's tick: quick enough for the fade hand-off, light enough idle.
const TICK: Duration = Duration::from_millis(80);
/// While a card is up, how often it is raised over the game again.
const RAISE_EVERY: Duration = Duration::from_millis(600);

/// Window size in logical pixels (96 DPI), with room around the card for its
/// shadow; `EDGE` is the visual margin to the work area's top-right corner.
const OUTER_W: f64 = 396.0;
const OUTER_H: f64 = 112.0;
const EDGE: f64 = 12.0;

/// One unlock the watcher saw, as the overlay needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Unlock {
    pub game_id: String,
    /// The game's title, as the library shows it.
    pub game: String,
    /// The achievement's display name.
    pub title: String,
    /// Its description, or the game's title when it has none.
    pub description: String,
    pub icon: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Unlock,
    /// Several unlocks that came faster than cards: shown as one count.
    Summary,
    /// Settings' Test button.
    Test,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Unlock => "unlock",
            Kind::Summary => "summary",
            Kind::Test => "test",
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    kind: Kind,
    /// None: a test card (or a summary whose game is gone), shown whenever.
    game_id: Option<String>,
    game: String,
    title: String,
    description: String,
    icon: Option<String>,
    count: Option<usize>,
}

/// What the overlay page draws. `camelCase` for the TypeScript side.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    /// New for every card shown, so the page restarts its animation (and sound).
    pub id: u64,
    /// `unlock`, `summary` or `test`.
    pub kind: &'static str,
    pub game: String,
    pub title: String,
    pub description: String,
    pub icon: Option<String>,
    /// For `summary`: how many unlocks it stands for.
    pub count: Option<usize>,
    /// Cards still to come after this one.
    pub more: usize,
    /// How long this card stays up (ms): the page draws its progress bar.
    pub duration_ms: u64,
}

/// What `achievement_overlay_state` answers: the card on screen now, if any.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub card: Option<Card>,
    pub leaving: bool,
}

/// Waiting unlocks, plus the count summed into the last card.
#[derive(Debug, Default)]
struct Queue {
    waiting: VecDeque<Entry>,
    extra: usize,
    /// `(game id, game title)` the `extra` unlocks came from.
    extra_game: Option<(String, String)>,
}

impl Queue {
    fn push(&mut self, e: Entry) {
        // A test card has no game and is never summed into a count.
        if self.waiting.len() < WAIT || e.game_id.is_none() {
            self.waiting.push_back(e);
            return;
        }
        self.extra += 1;
        if self.extra_game.is_none() {
            self.extra_game = e.game_id.clone().map(|id| (id, e.game));
        }
    }

    fn is_empty(&self) -> bool {
        self.waiting.is_empty() && self.extra == 0
    }

    /// Cards still to come after the one that is about to be taken.
    fn more_after(&self) -> usize {
        self.waiting.len() + usize::from(self.extra > 0)
    }

    /// Drop unlocks for games that are no longer running.
    fn trim(&mut self, running: &HashSet<&str>) {
        self.waiting.retain(|e| e.game_id.as_deref().is_none_or(|g| running.contains(g)));
        if self.extra > 0 && self.extra_game.as_ref().is_some_and(|(id, _)| !running.contains(id.as_str())) {
            self.extra = 0;
            self.extra_game = None;
        }
    }

    /// The next card in line: the oldest waiting unlock, else a sum of the
    /// `extra` ones. `more` counts what remains behind it.
    fn next_card(&mut self, next_id: &mut u64) -> Option<(Entry, Card)> {
        let entry = if let Some(e) = self.waiting.pop_front() {
            e
        } else if self.extra > 0 {
            let n = std::mem::take(&mut self.extra);
            let (game_id, game) = self.extra_game.take().unwrap_or_default();
            Entry {
                kind: Kind::Summary,
                game_id: (!game_id.is_empty()).then_some(game_id),
                game: game.clone(),
                title: format!("+{n} more achievement{}", if n == 1 { "" } else { "s" }),
                description: "Unlocked faster than cards could show them.".into(),
                icon: None,
                count: Some(n),
            }
        } else {
            return None;
        };
        let more = self.more_after();
        *next_id += 1;
        let card = Card {
            id: *next_id,
            kind: entry.kind.as_str(),
            game: entry.game.clone(),
            title: entry.title.clone(),
            description: entry.description.clone(),
            icon: entry.icon.clone(),
            count: entry.count,
            more,
            duration_ms: SHOW.as_millis() as u64,
        };
        Some((entry, card))
    }
}

struct Active {
    card: Card,
    game_id: Option<String>,
    started: Instant,
    /// Set while its game is not in front: the clock stops until it is back.
    paused: Option<Instant>,
    /// The page was told to fade out for this card.
    leaving: bool,
}

#[derive(Default)]
struct Inner {
    queue: Queue,
    current: Option<Active>,
    next_id: u64,
}

impl Inner {
    fn has_work(&self) -> bool {
        self.current.is_some() || !self.queue.is_empty()
    }

    /// Take the next card, if one is waiting, and make it current. The caller
    /// emits it and starts showing the window.
    fn start_next(&mut self) -> Option<Card> {
        if self.current.is_some() {
            return None;
        }
        let (entry, card) = self.queue.next_card(&mut self.next_id)?;
        self.current = Some(Active { card: card.clone(), game_id: entry.game_id, started: Instant::now(), paused: None, leaving: false });
        Some(card)
    }

    fn clear(&mut self) {
        self.queue.waiting.clear();
        self.queue.extra = 0;
        self.queue.extra_game = None;
        self.current = None;
    }
}

/// The overlay's state, managed with the app (`app.manage(Overlay::default())`).
#[derive(Default)]
pub struct Overlay {
    inner: Mutex<Inner>,
}

impl Overlay {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/* Pure placement, for the tests */

/// The outer window rectangle `(x, y, width, height)` in physical pixels for
/// the top-right corner of a work area `(left, top, right, bottom)`, at `dpi`.
/// Pure, so the tests cover 100% / 125% / 150% and monitors left of and below
/// the primary one (negative coordinates).
pub fn corner_rect(work: (i32, i32, i32, i32), dpi: u32) -> (i32, i32, i32, i32) {
    let scale = f64::from(dpi.max(1)) / 96.0;
    let (left, top, right, bottom) = work;
    let w = (OUTER_W * scale).round() as i32;
    let h = (OUTER_H * scale).round() as i32;
    let edge = (EDGE * scale).round() as i32;
    // A work area smaller than the card (a monitor reporting nonsense, or a
    // tiny remote desktop) keeps the card's top-right corner on its top-left.
    let x = (right - w - edge).max(left);
    let y = (top + edge).min((bottom - h).max(top));
    (x, y, w, h)
}

/* What the rest of the app calls */

/// Start the presenter. Called once from the app's setup; no window is made
/// until a game starts (`warm`) or the user tests it.
pub fn init(app: &AppHandle) {
    #[cfg(windows)]
    imp::init(app);
    #[cfg(not(windows))]
    let _ = app;
}

/// A game Kryoto starts is beginning: make sure the overlay's window is built
/// while the game loads, so the first unlock does not wait for WebView2.
pub fn warm<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(windows)]
    imp::warm(app);
    #[cfg(not(windows))]
    let _ = app;
}

/// Settings' switch changed: build the window when turned on, close it and
/// forget anything queued when turned off.
pub fn sync<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(windows)]
    imp::sync(app);
    #[cfg(not(windows))]
    let _ = app;
}

/// An achievement unlocked while its game runs. Takes the card into the queue
/// and returns whether the overlay will show it; `false` means the watcher
/// keeps the launcher's own notification as before.
pub fn unlocked<R: Runtime>(app: &AppHandle<R>, unlock: Unlock) -> bool {
    #[cfg(windows)]
    {
        imp::unlocked(app, unlock)
    }
    #[cfg(not(windows))]
    {
        let _ = (app, unlock);
        false
    }
}

fn snapshot<R: Runtime>(app: &AppHandle<R>) -> Snapshot {
    let Some(overlay) = app.try_state::<Overlay>() else { return Snapshot { card: None, leaving: false } };
    let inner = overlay.lock();
    let current = inner.current.as_ref();
    Snapshot { card: current.map(|a| a.card.clone()), leaving: current.is_some_and(|a| a.leaving) }
}

/// The page asks once when it loads what is on screen, in case a card started
/// while its view was still loading (the events before that are lost).
#[tauri::command(async)]
pub fn achievement_overlay_state(app: AppHandle) -> Snapshot {
    snapshot(&app)
}

/// Settings' Test button: one card over Kryoto itself, no game needed.
#[tauri::command(async)]
pub fn achievement_overlay_test(app: AppHandle) -> Result<(), String> {
    #[cfg(windows)]
    {
        imp::test(&app)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err("Achievement pop-ups over games are on Windows for now.".into())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tauri::window::Color;
    use tauri::{Emitter, WebviewUrl, WebviewWindowBuilder};
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, SetWindowLongPtrW, SetWindowPos, ShowWindow, GA_ROOT, GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, SW_HIDE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    static WORKER: AtomicBool = AtomicBool::new(false);

    fn enabled<R: Runtime>(app: &AppHandle<R>) -> bool {
        crate::settings::load(app).achievement_overlay
    }

    pub fn init(app: &AppHandle) {
        if WORKER.swap(true, Ordering::SeqCst) {
            return;
        }
        let app = app.clone();
        let spawned = std::thread::Builder::new().name("achievement-overlay".into()).spawn(move || present(app));
        if spawned.is_err() {
            WORKER.store(false, Ordering::SeqCst);
        }
    }

    /// Build the overlay window (hidden) on the window thread and wait for it.
    /// Safe from any thread that is not the window thread itself. `forced` is
    /// Settings' Test button with the setting still off: the card shows once
    /// and the window puts itself away when it is done.
    fn ensure<R: Runtime>(app: &AppHandle<R>, forced: bool) -> Result<(), String> {
        if app.get_webview_window(LABEL).is_some() {
            return Ok(());
        }
        if !forced && !enabled(app) {
            return Err("Turn on in-game achievement notifications first.".into());
        }
        // KB-0370: window creation is posted to the event loop, never done
        // inside a handler or another window's callback.
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = app.clone();
        crate::system::later(app, move || {
            let result = if handle.get_webview_window(LABEL).is_some() { Ok(()) } else { create(&handle) };
            let _ = tx.send(result);
        });
        rx.recv_timeout(Duration::from_secs(8)).map_err(|_| "The achievement overlay did not open in time.".to_string())?
    }

    fn create<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
        let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::default())
            .title("Kryoto achievements")
            .inner_size(OUTER_W, OUTER_H)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            .decorations(false)
            .transparent(true)
            .background_color(Color(0, 0, 0, 0))
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false)
            // Shown only by `show` below, once there is a card and its game is
            // in front, so it never flashes a square or an old card.
            .visible(false)
            .build()
            .map_err(|e| e.to_string())?;
        // Every click and tap goes through to the game, whichever pixel it lands on.
        let _ = window.set_ignore_cursor_events(true);
        // A tool window that cannot be activated: showing it never takes the
        // game's foreground, and it stays out of the taskbar and Alt+Tab.
        if let Ok(hwnd) = window.hwnd() {
            // SAFETY: a live top-level window of this process; style bits only.
            unsafe {
                let ex = GetWindowLongPtrW(hwnd.0 as HWND, GWL_EXSTYLE);
                let want = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT) as isize;
                if ex & want != want {
                    SetWindowLongPtrW(hwnd.0 as HWND, GWL_EXSTYLE, ex | want);
                }
            }
        }
        crate::logging::info("achievements", "overlay window ready");
        Ok(())
    }

    pub fn warm<R: Runtime>(app: &AppHandle<R>) {
        if !enabled(app) || app.get_webview_window(LABEL).is_some() {
            return;
        }
        let app = app.clone();
        let _ = std::thread::Builder::new().name("achievement-overlay-warm".into()).spawn(move || {
            if let Err(e) = ensure(&app, false) {
                crate::logging::warn("achievements", &format!("overlay window: {e}"));
            }
        });
    }

    fn close<R: Runtime>(app: &AppHandle<R>) {
        if let Some(overlay) = app.try_state::<Overlay>() {
            overlay.lock().clear();
        }
        let handle = app.clone();
        crate::system::later(app, move || {
            if let Some(w) = handle.get_webview_window(LABEL) {
                let _ = w.close();
            }
        });
    }

    pub fn sync<R: Runtime>(app: &AppHandle<R>) {
        if enabled(app) {
            warm(app);
        } else {
            close(app);
        }
    }

    pub fn unlocked<R: Runtime>(app: &AppHandle<R>, unlock: Unlock) -> bool {
        if !enabled(app) || app.get_webview_window(LABEL).is_none() {
            return false;
        }
        let Some(overlay) = app.try_state::<Overlay>() else { return false };
        let entry = Entry {
            kind: Kind::Unlock,
            game_id: Some(unlock.game_id),
            game: unlock.game,
            title: unlock.title,
            description: unlock.description,
            icon: unlock.icon,
            count: None,
        };
        overlay.lock().queue.push(entry);
        true
    }

    pub fn test<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
        // Works even before the setting's save lands, or while it is off.
        ensure(app, true)?;
        let overlay = app.try_state::<Overlay>().ok_or("The achievement overlay is not ready yet.")?;
        overlay.lock().queue.push(Entry {
            kind: Kind::Test,
            game_id: None,
            game: "Kryoto".into(),
            title: "Test achievement".into(),
            description: "This is how an unlock looks while you play.".into(),
            icon: None,
            count: None,
        });
        Ok(())
    }

    /* Win32: what is in front, where the overlay goes, and showing it without a sound */

    /// The running games' roots, with the id the overlay keys cards by.
    fn running_games(app: &AppHandle) -> Vec<(String, u32)> {
        app.try_state::<crate::library::Running>()
            .and_then(|r| r.0.lock().ok().map(|m| m.iter().filter_map(|(id, s)| s.pid().map(|p| (id.clone(), p))).collect()))
            .unwrap_or_default()
    }

    /// The root window in front (top-level, never a tool window or child).
    fn foreground_root() -> Option<isize> {
        // SAFETY: plain queries on the foreground window; null is handled.
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return None;
            }
            let root = GetAncestor(fg, GA_ROOT);
            Some(if root.is_null() { fg as isize } else { root as isize })
        }
    }

    /// The root window in front, when it belongs to one of the running games:
    /// the game's id and handle. One process snapshot covers all the games'
    /// trees, so a game window owned by a child process still counts.
    fn foreground_game(games: &[(String, u32)]) -> Option<(String, isize)> {
        if games.is_empty() {
            return None;
        }
        let root = foreground_root()?;
        let mut pid = 0u32;
        // SAFETY: a live handle and an out-pointer to a local.
        unsafe {
            GetWindowThreadProcessId(root as HWND, &mut pid);
        }
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let roots: Vec<u32> = games.iter().map(|(_, p)| *p).collect();
        let trees = kryoto_repair::window_capture::process_trees(&roots);
        games.iter().zip(trees).find(|(_, tree)| tree.contains(&pid)).map(|((id, _), _)| (id.clone(), root))
    }

    /// Where the overlay goes, in physical pixels: the work area's top-right
    /// corner of the monitor `target` is on (the primary monitor when there is
    /// no target), at that monitor's effective DPI.
    fn placement(target: Option<isize>) -> Option<(i32, i32, i32, i32)> {
        // SAFETY: monitor and DPI queries on a handle from `GetForegroundWindow`
        // (or null, meaning the primary monitor); out-pointers to locals.
        unsafe {
            let (mon, dpi) = match target {
                Some(h) => {
                    let mon = MonitorFromWindow(h as HWND, MONITOR_DEFAULTTONEAREST);
                    if mon.is_null() {
                        return None;
                    }
                    let (mut dx, mut dy) = (96u32, 96u32);
                    if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) != 0 || dx == 0 {
                        dx = 96;
                    }
                    (mon, dx)
                }
                None => {
                    let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
                    if mon.is_null() {
                        return None;
                    }
                    let (mut dx, mut dy) = (96u32, 96u32);
                    if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) != 0 || dx == 0 {
                        dx = 96;
                    }
                    (mon, dx)
                }
            };
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut info) == 0 {
                return None;
            }
            let r: RECT = info.rcWork;
            Some(corner_rect((r.left, r.top, r.right, r.bottom), dpi))
        }
    }

    /// Show and place the overlay without activating it, above the game.
    fn show(hwnd: isize, rect: (i32, i32, i32, i32)) {
        let (x, y, w, h) = rect;
        // SAFETY: our own live top-level window; SW_SHOWNOACTIVATE and
        // SWP_NOACTIVATE keep the game's foreground and focus.
        unsafe {
            ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd as HWND, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
        }
    }

    /// Put it back on top if the game raised something over it; no move or resize.
    fn raise(hwnd: isize) {
        // SAFETY: our own live top-level window, no activation.
        unsafe {
            SetWindowPos(hwnd as HWND, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE);
        }
    }

    fn hide(hwnd: isize) {
        // SAFETY: our own live top-level window; hiding never changes focus.
        unsafe {
            ShowWindow(hwnd as HWND, SW_HIDE);
        }
    }

    /* The presenter */

    /// One thread for the app's life: advances the queue, pauses while a card's
    /// game is not in front, shows the window without focus, and hides it
    /// again. Does nothing but sleep while there is no card.
    fn present(app: AppHandle) {
        // Where the overlay was last put, and when it was last raised.
        let mut shown_at: Option<(i32, i32, i32, i32)> = None;
        let mut raised_at: Option<Instant> = None;

        loop {
            std::thread::sleep(TICK);
            if crate::system::EXITING.load(Ordering::SeqCst) {
                break;
            }
            let Some(window) = app.get_webview_window(LABEL) else {
                // No window (not built yet, or the setting is off / app closing):
                // forget anything that was waiting for it.
                if let Some(overlay) = app.try_state::<Overlay>() {
                    overlay.lock().clear();
                }
                shown_at = None;
                raised_at = None;
                continue;
            };
            let Ok(hwnd) = window.hwnd() else { continue };
            let hwnd = hwnd.0 as isize;
            if !enabled(&app) {
                // The setting is off. A window made only for Settings' Test
                // card stays until that card is done, then goes away again.
                let busy = app.try_state::<Overlay>().is_some_and(|o| o.lock().has_work());
                if !busy {
                    let _ = window.close();
                    shown_at = None;
                    raised_at = None;
                    continue;
                }
            }
            let Some(overlay) = app.try_state::<Overlay>() else { continue };

            let now = Instant::now();
            let mut emit_card: Option<Card> = None;
            let mut emit_leave = false;
            let mut want_show: Option<(i32, i32, i32, i32)> = None;
            let mut want_hide = false;

            {
                let mut inner = overlay.lock();
                if !inner.has_work() {
                    want_hide = shown_at.take().is_some();
                    raised_at = None;
                } else {
                    let games = running_games(&app);
                    let running: HashSet<&str> = games.iter().map(|(id, _)| id.as_str()).collect();
                    inner.queue.trim(&running);
                    if inner.current.as_ref().is_some_and(|a| a.game_id.as_deref().is_some_and(|g| !running.contains(g))) {
                        inner.current = None;
                    }
                    // The game in front, once. A test card needs no game.
                    let front = foreground_game(&games);
                    let front_root = foreground_root();

                    // Advance the card on screen when its time is up and its game
                    // is in front; while the game is away the clock is stopped.
                    if let Some(active) = inner.current.as_mut() {
                        let in_front = active.game_id.is_none() || front.as_ref().is_some_and(|(g, _)| active.game_id.as_deref() == Some(g.as_str()));
                        if in_front {
                            if let Some(paused) = active.paused.take() {
                                // Back in front: the time away did not count, and
                                // the page shows the card again from here, its
                                // bar for what is left of the five seconds. A
                                // card caught in its last moment gets long enough
                                // to be read (and for its fade back in).
                                active.started += now.saturating_duration_since(paused);
                                active.leaving = false;
                                let mut left = SHOW.saturating_sub(now.saturating_duration_since(active.started));
                                if left < RESUME_MIN {
                                    left = RESUME_MIN;
                                    active.started = now.checked_sub(SHOW - left).unwrap_or(now);
                                }
                                emit_card = Some(Card { duration_ms: left.as_millis() as u64, ..active.card.clone() });
                            }
                            if now.saturating_duration_since(active.started) >= SHOW {
                                inner.current = None;
                            }
                        } else if active.paused.is_none() {
                            active.paused = Some(now);
                        }
                    }

                    // Start the next card only when its game is the one in front
                    // (a test card and anything without a game starts regardless).
                    if inner.current.is_none() {
                        let next_game: Option<String> = inner
                            .queue
                            .waiting
                            .front()
                            .map(|e| e.game_id.clone())
                            .unwrap_or_else(|| inner.queue.extra_game.as_ref().map(|(id, _)| id.clone()));
                        let ready = match next_game.as_deref() {
                            Some(g) => front.as_ref().is_some_and(|(id, _)| id == g),
                            None => true,
                        };
                        if ready {
                            if let Some(card) = inner.start_next() {
                                emit_card = Some(card);
                            }
                        }
                    }

                    // Decide the window's fate for the card on screen now.
                    if let Some(active) = inner.current.as_mut() {
                        let in_front = active.game_id.is_none() || front.as_ref().is_some_and(|(g, _)| active.game_id.as_deref() == Some(g.as_str()));
                        if !in_front {
                            want_hide = shown_at.take().is_some();
                            raised_at = None;
                        } else {
                            let due = active.started + SHOW;
                            if !active.leaving && now + LEAVE >= due {
                                active.leaving = true;
                                emit_leave = true;
                            }
                            want_show = if active.game_id.is_some() {
                                front.as_ref().map(|(_, h)| *h).or(front_root)
                            } else {
                                front_root
                            }
                            .and_then(|target| placement(Some(target)))
                            .or_else(|| placement(None));
                        }
                    } else {
                        want_hide = shown_at.take().is_some();
                        raised_at = None;
                    }
                }

                // Window work under the lock so the next tick cannot race it.
                if want_hide {
                    hide(hwnd);
                    shown_at = None;
                    raised_at = None;
                } else if let Some(rect) = want_show {
                    if shown_at != Some(rect) {
                        show(hwnd, rect);
                        shown_at = Some(rect);
                        raised_at = Some(now);
                    } else if raised_at.is_none_or(|at| now.saturating_duration_since(at) >= RAISE_EVERY) {
                        raise(hwnd);
                        raised_at = Some(now);
                    }
                }
            }

            // Events after the window work: by the time the page hears about a
            // new card the window is already up (its sound may play at once).
            if emit_leave {
                let _ = app.emit_to(LABEL, "achievement-overlay-leave", ());
            }
            if let Some(card) = emit_card {
                let _ = app.emit_to(LABEL, "achievement-overlay", &card);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlock(game: &str, n: usize) -> Entry {
        Entry {
            kind: Kind::Unlock,
            game_id: Some(game.into()),
            game: game.into(),
            title: format!("Achievement {n}"),
            description: format!("Did thing {n}"),
            icon: None,
            count: None,
        }
    }

    #[test]
    fn the_card_sits_in_the_top_right_corner_at_every_scale() {
        // 1920x1080 at 100%: 396x112, 12 px from the right and the top.
        assert_eq!(corner_rect((0, 0, 1920, 1080), 96), (1512, 12, 396, 112));
        // 150%: the card and its margin grow with the monitor's effective DPI.
        let (x, y, w, h) = corner_rect((0, 0, 2880, 1620), 144);
        assert_eq!((w, h), (594, 168));
        assert_eq!((x, y), (2880 - 594 - 18, 18));
        // 125%.
        let (x, y, w, h) = corner_rect((0, 0, 2400, 1350), 120);
        assert_eq!((w, h), (495, 140));
        assert_eq!((x, y), (2400 - 495 - 15, 15));
    }

    #[test]
    fn the_corner_follows_the_monitors_work_area_wherever_it_is() {
        // A monitor left of the primary one: negative coordinates, with its
        // taskbar at the top (the work area starts below it).
        assert_eq!(corner_rect((-1920, 40, 0, 1080), 96), (-396 - 12, 40 + 12, 396, 112));
        // A work area at an offset (monitor to the right / below).
        assert_eq!(corner_rect((1920, 200, 3840, 1280), 96), (3840 - 396 - 12, 212, 396, 112));
        // A monitor smaller than the card (nonsense, or a tiny remote desktop)
        // keeps its top-left corner instead of going off-screen.
        let (x, y, w, h) = corner_rect((10, 20, 110, 70), 96);
        assert_eq!((x, y), (10, 20));
        assert_eq!((w, h), (396, 112));
        // Never above the work area's top.
        let (_, y, _, _) = corner_rect((0, 0, 1920, 50), 96);
        assert_eq!(y, 0);
    }

    #[test]
    fn unlocks_queue_in_order_and_cards_count_what_is_still_to_come() {
        let mut q = Queue::default();
        for n in 1..=6 {
            q.push(unlock("g", n));
        }
        // Four wait their turn; the two past that are summed at the end.
        assert_eq!(q.waiting.len(), WAIT);
        assert_eq!((q.extra, q.extra_game.as_ref().map(|(a, b)| (a.as_str(), b.as_str()))), (2, Some(("g", "g"))));

        let mut next_id = 0;
        let (entry, first) = q.next_card(&mut next_id).unwrap();
        assert_eq!(entry.title, "Achievement 1");
        assert_eq!((first.id, first.kind, first.more), (1, "unlock", 4));
        assert_eq!(first.duration_ms, SHOW.as_millis() as u64);
        let (_, second) = q.next_card(&mut next_id).unwrap();
        assert_eq!((second.id, second.more), (2, 3));
        let (_, third) = q.next_card(&mut next_id).unwrap();
        assert_eq!((third.title.as_str(), third.more), ("Achievement 3", 2));
        let (_, fourth) = q.next_card(&mut next_id).unwrap();
        assert_eq!((fourth.title.as_str(), fourth.more), ("Achievement 4", 1));
        let (entry, sum) = q.next_card(&mut next_id).unwrap();
        assert_eq!((entry.kind, sum.kind, sum.count, sum.more), (Kind::Summary, "summary", Some(2), 0));
        assert_eq!((sum.title.as_str(), sum.game.as_str()), ("+2 more achievements", "g"));
        assert!(q.next_card(&mut next_id).is_none());
        assert!(q.is_empty());
    }

    #[test]
    fn one_card_at_a_time_and_an_idle_queue_has_nothing_to_show() {
        let mut inner = Inner::default();
        assert!(!inner.has_work());
        assert!(inner.start_next().is_none());
        inner.queue.push(unlock("g", 1));
        inner.queue.push(unlock("g", 2));
        let first = inner.start_next().unwrap();
        assert_eq!(first.title, "Achievement 1");
        // A second start while one is on screen does nothing.
        assert!(inner.start_next().is_none());
        inner.current = None;
        let second = inner.start_next().unwrap();
        assert_eq!(second.title, "Achievement 2");
        assert_eq!(second.id, first.id + 1);
        inner.current = None;
        assert!(inner.start_next().is_none());
        assert!(!inner.has_work());
    }

    #[test]
    fn a_game_that_stops_running_takes_only_its_own_unlocks_with_it() {
        let mut q = Queue::default();
        q.push(unlock("hades", 1));
        q.push(unlock("celeste", 1));
        q.push(unlock("hades", 2));
        let running: HashSet<&str> = ["celeste"].into_iter().collect();
        q.trim(&running);
        let titles: Vec<String> = q.waiting.iter().map(|e| e.title.clone()).collect();
        assert_eq!(titles, ["Achievement 1"]);
        let mut next_id = 0;
        let (entry, _) = q.next_card(&mut next_id).unwrap();
        assert_eq!(entry.game_id.as_deref(), Some("celeste"));

        // A sum whose game ended is dropped too; one whose game still runs stays.
        let mut q = Queue::default();
        for n in 1..=(WAIT + 3) {
            q.push(unlock("hades", n));
        }
        let running: HashSet<&str> = ["celeste"].into_iter().collect();
        q.trim(&running);
        assert_eq!((q.extra, q.waiting.len()), (0, 0));
        let mut q = Queue::default();
        for n in 1..=(WAIT + 3) {
            q.push(unlock("hades", n));
        }
        let running: HashSet<&str> = ["hades"].into_iter().collect();
        q.trim(&running);
        assert_eq!((q.extra, q.waiting.len()), (3, WAIT));
    }

    #[test]
    fn clearing_drops_the_card_on_screen_and_everything_waiting() {
        let mut inner = Inner::default();
        for n in 1..=(WAIT + 2) {
            inner.queue.push(unlock("g", n));
        }
        inner.start_next().unwrap();
        inner.clear();
        assert!(!inner.has_work());
        assert_eq!(inner.next_id, 1);
    }
}
