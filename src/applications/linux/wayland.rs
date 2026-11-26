use std::{collections::HashMap, env, os::unix::net::UnixStream, path::PathBuf};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    backend::ObjectId,
    event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_seat},
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as wlr_handle, zwlr_foreign_toplevel_manager_v1 as wlr_list,
};

use super::{Target, Window};

/// Use only window lists the compositor advertises to regular clients.
pub(super) fn windows() -> Option<Vec<Window>> {
    let conn = connect()?;
    let (globals, mut queue) = registry_queue_init::<Events>(&conn).ok()?;
    let qh = queue.handle();
    let _ext = globals
        .bind::<ext_list::ExtForeignToplevelListV1, _, _>(&qh, 1..=1, ())
        .ok();
    let _wlr = if _ext.is_none() {
        Some(
            globals
                .bind::<wlr_list::ZwlrForeignToplevelManagerV1, _, _>(&qh, 1..=1, ())
                .ok()?,
        )
    } else {
        None
    };
    let mut events = Events::default();
    queue.roundtrip(&mut events).ok()?;
    if events.finished {
        return None;
    }
    Some(
        events
            .windows
            .into_iter()
            .filter_map(|(id, window)| {
                let (app_id, title) = window.committed?;
                Some(Window {
                    key: id.protocol_id(),
                    target: Target::Wayland {
                        app_id: app_id.clone(),
                        title: title.clone(),
                    },
                    app_id,
                    title,
                    pid: None,
                })
            })
            .collect(),
    )
}

/// Activates a window of `app_id`, or titled `title` where that's empty.
/// Only wlroots' toplevel management can; ext-foreign-toplevel-list only lists.
pub(super) fn activate(app_id: &str, title: &str) -> Result<(), String> {
    const UNSUPPORTED: &str = "This compositor doesn't let other apps bring windows forward.";

    let conn = connect().ok_or("Could not connect to the Wayland compositor.")?;
    let (globals, mut queue) =
        registry_queue_init::<Events>(&conn).map_err(|e| format!("Wayland: {e}"))?;
    let qh = queue.handle();
    let _wlr = globals
        .bind::<wlr_list::ZwlrForeignToplevelManagerV1, _, _>(&qh, 1..=1, ())
        .map_err(|_| UNSUPPORTED)?;
    let seat = globals
        .bind::<wl_seat::WlSeat, _, _>(&qh, 1..=1, ())
        .map_err(|_| "The Wayland compositor has no seat.")?;

    let mut events = Events::default();
    queue
        .roundtrip(&mut events)
        .map_err(|e| format!("Wayland: {e}"))?;

    // Oldest first, for a steady pick among an app's windows.
    let mut matches: Vec<ObjectId> = events
        .windows
        .iter()
        .filter(|(_, window)| {
            window.committed.as_ref().is_some_and(|(id, name)| {
                if app_id.is_empty() {
                    name == title
                } else {
                    id == app_id
                }
            })
        })
        .map(|(id, _)| id.clone())
        .collect();
    matches.sort_by_key(ObjectId::protocol_id);

    let id = matches
        .into_iter()
        .next()
        .ok_or("The application's windows have closed.")?;
    let handle = wlr_handle::ZwlrForeignToplevelHandleV1::from_id(&conn, id)
        .map_err(|e| format!("Wayland: {e}"))?;
    handle.unset_minimized();
    handle.activate(&seat);

    // Wait for the compositor to have the requests before disconnecting.
    queue
        .roundtrip(&mut events)
        .map_err(|e| format!("Wayland: {e}"))?;

    Ok(())
}

/// Our own connection, so we never wait on the GUI thread's.
fn connect() -> Option<Connection> {
    // Do not consume a WAYLAND_SOCKET descriptor inherited by the application.
    let display =
        PathBuf::from(env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into()));
    let socket = if display.is_absolute() {
        display
    } else {
        PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?).join(display)
    };

    Connection::from_socket(UnixStream::connect(socket).ok()?).ok()
}

#[derive(Default)]
struct Toplevel {
    app_id: String,
    title: String,
    committed: Option<(String, String)>,
}

#[derive(Default)]
struct Events {
    windows: HashMap<ObjectId, Toplevel>,
    finished: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Events {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_list::ExtForeignToplevelListV1, ()> for Events {
    fn event(
        state: &mut Self,
        _: &ext_list::ExtForeignToplevelListV1,
        event: ext_list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_list::Event::Finished = event {
            state.finished = true;
        }
    }

    event_created_child!(Events, ext_list::ExtForeignToplevelListV1, [
        ext_list::EVT_TOPLEVEL_OPCODE => (ext_handle::ExtForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<wlr_list::ZwlrForeignToplevelManagerV1, ()> for Events {
    fn event(
        state: &mut Self,
        _: &wlr_list::ZwlrForeignToplevelManagerV1,
        event: wlr_list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wlr_list::Event::Finished = event {
            state.finished = true;
        }
    }

    event_created_child!(Events, wlr_list::ZwlrForeignToplevelManagerV1, [
        wlr_list::EVT_TOPLEVEL_OPCODE => (wlr_handle::ZwlrForeignToplevelHandleV1, ())
    ]);
}

// Both protocols publish app ID and title with the same done/closed semantics.
macro_rules! handle_events {
    ($module:ident, $handle:ident) => {
        impl Dispatch<$module::$handle, ()> for Events {
            fn event(
                state: &mut Self,
                handle: &$module::$handle,
                event: $module::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                use $module::Event;
                if let Event::Closed = event {
                    state.windows.remove(&handle.id());
                    handle.destroy();
                    return;
                }
                let window = state.windows.entry(handle.id()).or_default();
                match event {
                    Event::AppId { app_id } => window.app_id = app_id,
                    Event::Title { title } => window.title = title,
                    Event::Done => {
                        window.committed = Some((window.app_id.clone(), window.title.clone()));
                    }
                    _ => {}
                }
            }
        }
    };
}

handle_events!(ext_handle, ExtForeignToplevelHandleV1);
handle_events!(wlr_handle, ZwlrForeignToplevelHandleV1);
