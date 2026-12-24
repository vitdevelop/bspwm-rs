//! Monitors whose output goes away or comes back.
//!
//! bspwm keeps the monitor of an unplugged output, with its desktops and
//! windows, marked unwired, and shows it again when the output returns
//! (`src/monitor.c` `update_monitors()`, `remove_unplugged_monitors` off by
//! default). With `remove_unplugged_monitors` on, its desktops move to the
//! last wired monitor (`merge_monitors()`) and it is removed
//! (`remove_monitor()`). A virtual output that is removed always merges.
//!
//! An output turned off (`bspc output NAME --off`, or an output-management
//! client such as kanshi) is different: its screen is still there but nobody
//! can see it, so nothing may stay on it. Its windows go to the same desktops
//! of another monitor and its monitor leaves the list, until `--on`.

use smithay::output::Output;
use smithay::reexports::wayland_server::backend::GlobalId;

use crate::state::{Backend, State};

/// The `wl_output` global of an output, kept so it can be destroyed when the
/// output goes (a stale global would still be offered to clients).
pub struct OutputGlobal(pub GlobalId);

/// `output` is gone: its surfaces, gamma and power controls, global and
/// hardware entry go, and its monitor is unwired, or merged into another and
/// removed when `merge` (or `remove_unplugged_monitors`) says so.
pub fn output_removed<Bd: Backend + 'static>(state: &mut State<Bd>, output: &Output, merge: bool) {
    let name = output.name();
    forget_output(state, output);
    state.adapter.hw.outputs.retain(|o| o.name != name);
    if let Some(index) = state.wm.monitors.iter().position(|m| m.name == name) {
        unplug_monitor(state, index, merge || state.wm.settings.remove_unplugged_monitors);
    }
    state.request_sync();
    state.backend_data.queue_redraw();
}

/// Takes away what clients have on `output`: panels, gamma and power controls,
/// its place in the space and its `wl_output`.
fn forget_output<Bd: Backend + 'static>(state: &mut State<Bd>, output: &Output) {
    crate::layers::close_all(output);
    crate::gamma::output_removed(state, output);
    crate::output_power::output_removed(state, output);
    state.space.unmap_output(output);
    if let Some(OutputGlobal(global)) = output.user_data().get::<OutputGlobal>() {
        state.display_handle.remove_global::<State<Bd>>(global.clone());
    }
}

/// Turns the output `name` off. Its windows go to the same desktops of another
/// monitor (`bsp_ipc::exec::withdraw_monitor`), its own monitor is kept in
/// `State::off_monitors`, and its hardware entry stays, with `enabled` off, so
/// that it is still listed and [`turn_on`] gives its settings back. Refused for
/// the only output that is on.
pub fn turn_off<Bd: Backend + 'static>(state: &mut State<Bd>, name: &str) -> Result<(), String> {
    let done = turn_off_screen(state, name);
    if let Some(hw) = state.adapter.hw.outputs.iter_mut().find(|o| o.name == name) {
        hw.enabled = done.is_err() && state.space.outputs().any(|o| o.name() == name);
    }
    done
}

fn turn_off_screen<Bd: Backend + 'static>(state: &mut State<Bd>, name: &str) -> Result<(), String> {
    let Some(output) = state.space.outputs().find(|o| o.name() == name).cloned() else {
        return Err(format!("output: '{name}' is not on.\n"));
    };
    if !state.space.outputs().any(|o| *o != output && !crate::headless::is_headless(o)) {
        return Err(format!("output: '{name}' is the only screen that is on.\n"));
    }
    // A screen and its monitor are linked by name: without the monitor, its
    // windows would be left on a dark screen.
    if !state.wm.monitors.iter().any(|m| m.name == name) {
        return Err(format!("output: no monitor is named '{name}'; if you renamed it (bspc monitor -n), give it that name back first.\n"));
    }
    Bd::disable_output(state, &output)?;
    forget_output(state, &output);
    if !withdraw(state, name) {
        if let Some(index) = state.wm.monitors.iter().position(|m| m.name == name) {
            unplug_monitor(state, index, false);
        }
    }
    // The pointer must not stay where no screen shows it.
    if let Some(at) = state.seat.get_pointer().map(|p| p.current_location()) {
        let on_screen = crate::input::clamp_to_outputs(state, at);
        if on_screen != at {
            let time = smithay::backend::input::InputTime::from_millis(state.clock.now().as_millis());
            crate::input::pointer_motion_to(state, on_screen, time);
        }
    }
    tracing::info!(name, "output turned off");
    state.request_sync();
    state.backend_data.queue_redraw();
    Ok(())
}

/// Moves the windows of the monitor `name` to another monitor and keeps it,
/// empty, in `State::off_monitors`. `false` when there is nowhere to move them.
fn withdraw<Bd: Backend + 'static>(state: &mut State<Bd>, name: &str) -> bool {
    let Some(index) = state.wm.monitors.iter().position(|m| m.name == name) else { return false };
    let Some(to) = bsp_ipc::exec::merge_target(&state.wm, index) else { return false };
    let Some(monitor) = crate::ipc::with_ops(state, |ctx, events| bsp_ipc::exec::withdraw_monitor(ctx, index, to, events)) else { return false };
    state.off_monitors.retain(|m| m.name() != name);
    state.off_monitors.push(monitor);
    true
}

/// Every screen that was on is unplugged (or, `leaving`, about to be taken away)
/// and one that was off was just turned on: the windows and the focus go there,
/// from all monitors without a screen, instead of waiting where nobody sees them.
/// With `remove_unplugged_monitors`, [`output_removed`] merges the leaving ones.
pub fn rescue<Bd: Backend + 'static>(state: &mut State<Bd>, leaving: &[String]) {
    // None of them is where another one's windows can go.
    for m in &mut state.wm.monitors {
        m.wired &= !leaving.contains(&m.name);
    }
    let names: Vec<String> = state.wm.monitors.iter().filter(|m| !m.wired).map(|m| m.name.clone()).collect();
    for name in names {
        if !state.wm.settings.remove_unplugged_monitors {
            if withdraw(state, &name) {
                tracing::info!(name, "its windows moved to the screen that was turned on");
            }
        } else if let (false, Some(index)) = (leaving.contains(&name), state.wm.monitors.iter().position(|m| m.name == name)) {
            unplug_monitor(state, index, true);
        }
    }
}

/// Where a new output goes: to the right of the others.
pub fn right_edge(space: &smithay::desktop::Space<smithay::desktop::Window>) -> i32 {
    space.outputs().filter_map(|o| space.output_geometry(o)).map(|g| g.loc.x + g.size.w).fold(0, i32::max)
}

/// Turns the output `name` on again, with its monitor and the settings it had
/// or was given meanwhile. Those are queued in the hardware model: the caller
/// applies them (`crate::ipc`).
pub fn turn_on<Bd: Backend + 'static>(state: &mut State<Bd>, name: &str) -> Result<(), String> {
    if state.space.outputs().any(|o| o.name() == name) {
        return Ok(());
    }
    let Some(index) = state.adapter.hw.outputs.iter().position(|o| o.name == name) else {
        return Err(format!("output: unknown output '{name}'.\n"));
    };
    // The backend adds an entry with the screen's defaults, as for a new one.
    let mut wanted = state.adapter.hw.outputs.remove(index);
    let result = Bd::enable_output(state, name);
    let added = state.adapter.hw.outputs.iter().position(|o| o.name == name);
    match (result, added) {
        (Ok(()), Some(at)) => {
            let hw = state.adapter.hw.outputs.remove(at);
            let index = index.min(state.adapter.hw.outputs.len());
            state.adapter.hw.outputs.insert(index, hw);
            wanted.enabled = true;
            let settings = state.adapter.hw.restore_actions(&[wanted], &[name.to_string()]);
            // One by one: another screen may be on that connector by now, and
            // lack the mode.
            for (name, setting) in &settings {
                if let Err(msg) = state.adapter.hw.set_output(name, setting) {
                    tracing::warn!(name, ?setting, "the output does not get an old setting back: {}", msg.trim());
                }
            }
            tracing::info!(name, "output turned on");
            Ok(())
        }
        (result, _) => {
            wanted.enabled = false;
            let index = index.min(state.adapter.hw.outputs.len());
            state.adapter.hw.outputs.insert(index, wanted);
            Err(result.err().unwrap_or_else(|| format!("output: '{name}' could not be turned on; the log says why.\n")))
        }
    }
}

/// The monitor an output named `name` had when it was turned off, if it was.
pub fn take_off_monitor(monitors: &mut Vec<bsp_ipc::exec::WithdrawnMonitor>, name: &str) -> Option<bsp_ipc::exec::WithdrawnMonitor> {
    let index = monitors.iter().position(|m| m.name() == name)?;
    Some(monitors.remove(index))
}

/// The monitor at `index` has lost its output: merged and removed with
/// `merge` (when another wired monitor exists), unwired otherwise. An unwired
/// monitor does not keep the focus if another one is shown: keys would go to a
/// window, and desktop hotkeys to desktops, that nobody sees. (bspwm leaves the
/// focus there.)
pub fn unplug_monitor<Bd: Backend + 'static>(state: &mut State<Bd>, index: usize, merge: bool) {
    match bsp_ipc::exec::merge_target(&state.wm, index) {
        Some(target) if merge => {
            crate::ipc::with_ops(state, |ctx, events| {
                bsp_ipc::exec::merge_monitors(ctx, index, target, events);
                // The focus goes where the desktops went, not to a neighbour that
                // may be a virtual output.
                if let (true, Some(desktop)) = (ctx.wm.focused_monitor == Some(index), ctx.wm.monitors[target].focused) {
                    bsp_ipc::exec::focus_node(ctx, bsp_ipc::exec::Coordinates { monitor: target, desktop, node: None }, events);
                }
                bsp_ipc::exec::remove_monitor(ctx, index, target, events);
            });
            tracing::info!(index, "monitor merged into another and removed");
        }
        target => {
            state.wm.monitors[index].wired = false;
            tracing::info!(name = state.wm.monitors[index].name, "monitor unwired; kept until its output returns");
            let shown = target.and_then(|t| state.wm.monitors[t].focused.map(|desktop| bsp_ipc::exec::Coordinates { monitor: t, desktop, node: None }));
            if let (true, Some(to)) = (state.wm.focused_monitor == Some(index), shown) {
                crate::ipc::with_ops(state, |ctx, events| bsp_ipc::exec::focus_node(ctx, to, events));
            }
        }
    }
}

/// An output named `name` appeared: the unwired monitor with that name, if
/// any, is wired again and its id returned (its desktops and windows come
/// back); `None` means a new monitor is needed. Finish with [`rewired`] once
/// the output has its rectangle.
pub fn rewire(wm: &mut bsp_core::wm::Wm, name: &str) -> Option<bsp_core::id::MonitorId> {
    let m = wm.monitors.iter_mut().find(|m| m.name == name && !m.wired)?;
    m.wired = true;
    Some(m.id)
}

/// Gives the monitor `id`, just wired again, its output's rectangle
/// (adapting and re-arranging its desktops, reporting `monitor_geometry`).
pub fn rewired<Bd: Backend + 'static>(state: &mut State<Bd>, id: bsp_core::id::MonitorId, rect: bsp_core::geometry::Rect) {
    let Some(index) = state.wm.monitor_index(id) else { return };
    crate::ipc::with_ops(state, |ctx, events| bsp_ipc::exec::set_monitor_rectangle(ctx, index, rect, events));
    tracing::info!(name = state.wm.monitors.iter().find(|m| m.id == id).map(|m| m.name.clone()), "unwired monitor shown again");
    state.request_sync();
}
