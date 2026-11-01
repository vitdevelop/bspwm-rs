//! A tiny X11 client for live-testing XWayland window management (run it in
//! the QEMU test VM with `DISPLAY` pointing at `bspwm-rs`'s Xwayland):
//!
//! ```text
//! x11_probe normal [--secs N]           a plain window
//! x11_probe dock TOP [--secs N]         a panel: type DOCK, TOP pixels of `_NET_WM_STRUT_PARTIAL` at the top
//! x11_probe dialog [--secs N]           type DIALOG (bspwm floats it centred)
//! x11_probe toolbar [--secs N]          type TOOLBAR (bspwm does not focus it)
//! x11_probe clip TEXT [--secs N]        owns CLIPBOARD and serves TEXT as UTF8_STRING
//! x11_probe paste                       asks for CLIPBOARD as UTF8_STRING and prints it
//! x11_probe grab [--secs N]             maps a window, grabs the keyboard (`XGrabKeyboard`) and prints every key press
//! x11_probe pgrab [--secs N]            maps a window and grabs the pointer (`XGrabPointer`), as a game does
//! x11_probe urgent [--secs N]           maps a window and sets the ICCCM urgency hint after two seconds
//! x11_probe fsreq [--secs N]            maps a window and at once asks for fullscreen (`_NET_WM_STATE` client message), as a game does
//! x11_probe argbchild [--secs N]        a window filled by a 32-bit ARGB child repainted red on each Expose (Spotify's structure)
//! x11_probe tree                        prints every window: map state, geometry, depth, WM_CLASS, WM_STATE (read-only)
//! x11_probe watch [--secs N]            prints every create/map/unmap/reparent/destroy and WM_STATE change (read-only)
//!
//! Every mapped window prints `button press <window>` for each click it gets,
//! and `_NET_WM_STATE [...]` / `_NET_WM_DESKTOP n` whenever the window manager changes them.
//! ```
//!
//! Every mode prints `mapped <id> <w>x<h>`-style lines a test script can grep.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, PropMode, SelectionNotifyEvent, WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

fn atom(conn: &RustConnection, name: &str) -> u32 {
    conn.intern_atom(false, name.as_bytes()).expect("intern").reply().expect("reply").atom
}

/// Prints `window`'s subtree: id, map state, geometry, depth, `WM_CLASS` and
/// `WM_STATE`. Read-only.
fn print_tree(conn: &RustConnection, window: u32, level: usize) {
    let Ok(Some(attrs)) = conn.get_window_attributes(window).map(|c| c.reply().ok()) else { return };
    let Ok(Some(geo)) = conn.get_geometry(window).map(|c| c.reply().ok()) else { return };
    let prop = |name: &str, ty: u32| {
        let a = atom(conn, name);
        conn.get_property(false, window, a, ty, 0, 64).ok().and_then(|c| c.reply().ok())
    };
    let class = prop("WM_CLASS", u32::from(AtomEnum::STRING))
        .map(|p| String::from_utf8_lossy(&p.value).replace('\0', " ").trim().to_string())
        .unwrap_or_default();
    let wm_state = prop("WM_STATE", AtomEnum::ANY.into())
        .and_then(|p| p.value32().and_then(|mut v| v.next()))
        .map(|s| match s {
            0 => "withdrawn",
            1 => "normal",
            3 => "iconic",
            _ => "?",
        })
        .unwrap_or("-");
    println!(
        "{:indent$}0x{window:08x} {:?} {}x{}+{}+{} depth={} or={} class=\"{class}\" wm_state={wm_state}",
        "",
        attrs.map_state,
        geo.width,
        geo.height,
        geo.x,
        geo.y,
        geo.depth,
        attrs.override_redirect,
        indent = level * 2
    );
    if let Ok(Some(tree)) = conn.query_tree(window).map(|c| c.reply().ok()) {
        for child in tree.children {
            print_tree(conn, child, level + 1);
        }
    }
}

/// Prints every create, map, unmap, reparent, destroy and `WM_STATE`/
/// `_NET_WM_STATE` change of every window for `secs` seconds. Only listens:
/// it selects notify events, never redirection.
fn watch(conn: &RustConnection, root: u32, secs: u64) {
    use x11rb::protocol::xproto::ChangeWindowAttributesAux;
    let listen = |w: u32| {
        let mask = EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE;
        let _ = conn.change_window_attributes(w, &ChangeWindowAttributesAux::new().event_mask(mask));
    };
    fn all(conn: &RustConnection, w: u32, out: &mut Vec<u32>) {
        out.push(w);
        if let Ok(Some(t)) = conn.query_tree(w).map(|c| c.reply().ok()) {
            for c in t.children {
                all(conn, c, out);
            }
        }
    }
    let mut existing = Vec::new();
    all(conn, root, &mut existing);
    for w in existing {
        listen(w);
    }
    let _ = conn.flush();
    let wm_state = atom(conn, "WM_STATE");
    let net_state = atom(conn, "_NET_WM_STATE");
    let start = Instant::now();
    let name = |w: u32| {
        conn.get_property(false, w, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 32)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|p| String::from_utf8_lossy(&p.value).to_string())
            .unwrap_or_default()
    };
    while start.elapsed() < Duration::from_secs(secs) {
        let Ok(Some(event)) = conn.poll_for_event() else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        let t = start.elapsed().as_secs_f64();
        match event {
            Event::CreateNotify(e) => {
                listen(e.window);
                let _ = conn.flush();
                println!("{t:8.3} create 0x{:08x} parent=0x{:08x} {}x{} or={}", e.window, e.parent, e.width, e.height, e.override_redirect);
            }
            Event::MapNotify(e) if e.event == e.window => println!("{t:8.3} map 0x{:08x} \"{}\"", e.window, name(e.window)),
            Event::UnmapNotify(e) if e.event == e.window => println!("{t:8.3} unmap 0x{:08x} \"{}\"", e.window, name(e.window)),
            Event::DestroyNotify(e) if e.event == e.window => println!("{t:8.3} destroy 0x{:08x}", e.window),
            Event::ReparentNotify(e) if e.event == e.window => {
                println!("{t:8.3} REPARENT 0x{:08x} \"{}\" -> parent=0x{:08x}", e.window, name(e.window), e.parent)
            }
            Event::PropertyNotify(e) if e.atom == wm_state || e.atom == net_state => {
                let what = if e.atom == wm_state { "WM_STATE" } else { "_NET_WM_STATE" };
                let value = conn
                    .get_property(false, e.window, e.atom, AtomEnum::ANY, 0, 8)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .and_then(|p| p.value32().map(|v| v.collect::<Vec<_>>()))
                    .unwrap_or_default();
                println!("{t:8.3} {what} 0x{:08x} = {value:?}", e.window);
            }
            _ => {}
        }
    }
}

/// Counts the enter/leave/motion events X delivers to `window` and its
/// children for `secs` seconds. Only listens (these events can be selected by
/// any number of clients).
fn watch_pointer(conn: &RustConnection, window: u32, secs: u64) {
    use x11rb::protocol::xproto::ChangeWindowAttributesAux;
    let mut windows = vec![window];
    if let Ok(Some(t)) = conn.query_tree(window).map(|c| c.reply().ok()) {
        windows.extend(t.children);
    }
    for w in &windows {
        let mask = EventMask::ENTER_WINDOW | EventMask::LEAVE_WINDOW | EventMask::POINTER_MOTION;
        let _ = conn.change_window_attributes(*w, &ChangeWindowAttributesAux::new().event_mask(mask));
    }
    let _ = conn.flush();
    println!("listening on {windows:x?}");
    let start = Instant::now();
    let (mut motion, mut enter, mut leave) = (0u32, 0u32, 0u32);
    while start.elapsed() < Duration::from_secs(secs) {
        match conn.poll_for_event() {
            Ok(Some(Event::MotionNotify(e))) => {
                motion += 1;
                if motion % 25 == 1 {
                    println!("{:7.3} motion 0x{:08x} at {},{}", start.elapsed().as_secs_f64(), e.event, e.event_x, e.event_y);
                }
            }
            Ok(Some(Event::EnterNotify(e))) => {
                enter += 1;
                println!("{:7.3} enter 0x{:08x}", start.elapsed().as_secs_f64(), e.event);
            }
            Ok(Some(Event::LeaveNotify(e))) => {
                leave += 1;
                println!("{:7.3} leave 0x{:08x}", start.elapsed().as_secs_f64(), e.event);
            }
            Ok(Some(_)) => {}
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break,
        }
    }
    println!("total: motion={motion} enter={enter} leave={leave}");
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    let mut positional = Vec::new();
    let mut secs = 60u64;
    while let Some(arg) = args.next() {
        if arg == "--secs" {
            secs = args.next().and_then(|v| v.parse().ok()).unwrap_or(60);
        } else {
            positional.push(arg);
        }
    }
    let (conn, screen_num) = RustConnection::connect(None).expect("cannot connect to the X server ($DISPLAY)");
    let screen = &conn.setup().roots[screen_num];
    if mode == "tree" {
        print_tree(&conn, screen.root, 0);
        return;
    }
    if mode == "watch" {
        watch(&conn, screen.root, secs);
        return;
    }
    if mode == "pointer" {
        let target = positional.first().and_then(|w| u32::from_str_radix(w.trim_start_matches("0x"), 16).ok()).expect("pointer WINDOW (hex)");
        watch_pointer(&conn, target, secs);
        return;
    }
    let sw = screen.width_in_pixels;
    let win = conn.generate_id().expect("id");
    let (w, h, x, y) = match mode.as_str() {
        "dock" => (sw, positional.first().and_then(|v| v.parse().ok()).unwrap_or(30u16), 0i16, 0i16),
        "dialog" => (300, 200, 10, 10),
        "toolbar" => (200, 80, 10, 10),
        _ => (400, 300, 10, 10),
    };
    conn.create_window(
        screen.root_depth,
        win,
        screen.root,
        x,
        y,
        w,
        h,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().background_pixel(screen.white_pixel).event_mask(EventMask::EXPOSURE | EventMask::PROPERTY_CHANGE | EventMask::KEY_PRESS | EventMask::BUTTON_PRESS),
    )
    .expect("create window");
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"x11probe\0X11Probe\0").expect("class");
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, mode.as_bytes()).expect("name");

    let type_atom = match mode.as_str() {
        "dock" => Some("_NET_WM_WINDOW_TYPE_DOCK"),
        "dialog" => Some("_NET_WM_WINDOW_TYPE_DIALOG"),
        "toolbar" => Some("_NET_WM_WINDOW_TYPE_TOOLBAR"),
        _ => None,
    };
    if let Some(name) = type_atom {
        let (kind, value) = (atom(&conn, "_NET_WM_WINDOW_TYPE"), atom(&conn, name));
        conn.change_property32(PropMode::REPLACE, win, kind, AtomEnum::ATOM, &[value]).expect("type");
    }
    if mode == "dock" {
        // left, right, top, bottom, left_start_y, left_end_y, right_start_y, right_end_y,
        // top_start_x, top_end_x, bottom_start_x, bottom_end_x
        let strut = [0, 0, h as u32, 0, 0, 0, 0, 0, 0, sw as u32 - 1, 0, 0];
        let property = atom(&conn, "_NET_WM_STRUT_PARTIAL");
        conn.change_property32(PropMode::REPLACE, win, property, AtomEnum::CARDINAL, &strut).expect("strut");
    }

    // A 32-bit ARGB child filling the window, with no background, painted red on
    // each Expose: the structure Spotify (CEF) shows once logged in.
    let mut argb_child = None;
    if mode == "argbchild" {
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == x11rb::protocol::xproto::VisualClass::TRUE_COLOR)
            .expect("no 32-bit TrueColor visual")
            .visual_id;
        let colormap = conn.generate_id().expect("id");
        conn.create_colormap(x11rb::protocol::xproto::ColormapAlloc::NONE, colormap, screen.root, visual).expect("colormap");
        let child = conn.generate_id().expect("id");
        conn.create_window(
            32,
            child,
            win,
            0,
            0,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new()
                .border_pixel(0)
                .colormap(colormap)
                .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS),
        )
        .expect("child");
        let gc = conn.generate_id().expect("id");
        conn.create_gc(gc, child, &x11rb::protocol::xproto::CreateGCAux::new().foreground(0xffd0_2020)).expect("gc");
        conn.map_window(child).expect("map child");
        argb_child = Some((child, gc, w, h));
    }

    let clipboard = atom(&conn, "CLIPBOARD");
    let utf8 = atom(&conn, "UTF8_STRING");
    let targets = atom(&conn, "TARGETS");
    let text = positional.first().cloned().unwrap_or_default();
    match mode.as_str() {
        "clip" => {
            conn.set_selection_owner(win, clipboard, x11rb::CURRENT_TIME).expect("owner");
            conn.flush().expect("flush");
            println!("owning CLIPBOARD with {text:?}");
        }
        "paste" => {
            let property = atom(&conn, "PASTE_PROBE");
            conn.convert_selection(win, clipboard, utf8, property, x11rb::CURRENT_TIME).expect("convert");
            conn.flush().expect("flush");
        }
        _ => {
            conn.map_window(win).expect("map");
            conn.flush().expect("flush");
            println!("mapped {win:#x} {w}x{h}");
        }
    }
    if mode == "grab" {
        // Give the window manager a moment to focus the new window first.
        std::thread::sleep(Duration::from_millis(1500));
        let status = conn.grab_keyboard(true, win, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC).expect("grab").reply().expect("grab reply").status;
        println!("keyboard grab: {status:?}");
    }
    if mode == "fsreq" {
        // Right after the map, before the window manager has answered, as SDL does.
        let (net_state, fullscreen) = (atom(&conn, "_NET_WM_STATE"), atom(&conn, "_NET_WM_STATE_FULLSCREEN"));
        let event = x11rb::protocol::xproto::ClientMessageEvent::new(32, win, net_state, [1u32, fullscreen, 0, 1, 0]);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        conn.send_event(false, screen.root, mask, event).expect("fullscreen request");
        conn.flush().expect("flush");
        println!("fullscreen requested");
    }
    if mode == "urgent" {
        std::thread::sleep(Duration::from_secs(2));
        // WM_HINTS: flags (InputHint | XUrgencyHint), input = true, the rest unused.
        let hints = [1u32 | 256, 1, 0, 0, 0, 0, 0, 0, 0];
        conn.change_property32(PropMode::REPLACE, win, AtomEnum::WM_HINTS, AtomEnum::WM_HINTS, &hints).expect("hints");
        conn.flush().expect("flush");
        println!("urgency hint set");
    }
    let net_state = atom(&conn, "_NET_WM_STATE");
    let net_desktop = atom(&conn, "_NET_WM_DESKTOP");
    if mode == "pgrab" {
        std::thread::sleep(Duration::from_millis(1500));
        let status = conn
            .grab_pointer(false, win, EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION, GrabMode::ASYNC, GrabMode::ASYNC, x11rb::NONE, x11rb::NONE, x11rb::CURRENT_TIME)
            .expect("grab")
            .reply()
            .expect("grab reply")
            .status;
        println!("pointer grab: {status:?}");
    }

    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        match conn.poll_for_event() {
            Ok(Some(Event::SelectionRequest(request))) => {
                let mut reply_property = request.property;
                if request.target == targets {
                    let _ = conn.change_property32(PropMode::REPLACE, request.requestor, request.property, AtomEnum::ATOM, &[targets, utf8]);
                } else if request.target == utf8 {
                    let _ = conn.change_property8(PropMode::REPLACE, request.requestor, request.property, utf8, text.as_bytes());
                } else {
                    reply_property = x11rb::NONE;
                }
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: reply_property,
                };
                let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify);
                let _ = conn.flush();
                println!("served a selection request");
            }
            Ok(Some(Event::SelectionNotify(notify))) => {
                if notify.property == x11rb::NONE {
                    println!("paste: the selection owner refused");
                } else if let Ok(reply) = conn.get_property(true, win, notify.property, AtomEnum::ANY, 0, 1024).map(|c| c.reply()) {
                    match reply {
                        Ok(reply) => println!("paste: {:?}", String::from_utf8_lossy(&reply.value)),
                        Err(err) => println!("paste: cannot read the property: {err}"),
                    }
                }
                if mode == "paste" {
                    return;
                }
            }
            Ok(Some(Event::Expose(e))) => {
                if let Some((child, gc, cw, ch)) = argb_child.filter(|c| c.0 == e.window) {
                    let rect = x11rb::protocol::xproto::Rectangle { x: 0, y: 0, width: cw, height: ch };
                    let _ = conn.poly_fill_rectangle(child, gc, &[rect]);
                    let _ = conn.flush();
                    println!("expose {:#x}: repainted", e.window);
                }
            }
            Ok(Some(Event::KeyPress(key))) => println!("key press {}", key.detail),
            Ok(Some(Event::ButtonPress(b))) => println!("button press {:#x} {}", b.event, b.detail),
            Ok(Some(Event::PropertyNotify(p))) if p.window == win && (p.atom == net_state || p.atom == net_desktop) => {
                let Ok(Ok(reply)) = conn.get_property(false, win, p.atom, AtomEnum::ANY, 0, 64).map(|c| c.reply()) else { continue };
                let values: Vec<u32> = reply.value32().map(|v| v.collect()).unwrap_or_default();
                if p.atom == net_desktop {
                    println!("_NET_WM_DESKTOP {}", values.first().copied().unwrap_or(u32::MAX));
                } else {
                    let names: Vec<String> = values
                        .iter()
                        .filter_map(|a| conn.get_atom_name(*a).ok()?.reply().ok())
                        .map(|r| String::from_utf8_lossy(&r.name).trim_start_matches("_NET_WM_STATE_").to_string())
                        .collect();
                    println!("_NET_WM_STATE {names:?}");
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    if mode == "paste" {
        println!("paste: timed out");
    }
}
