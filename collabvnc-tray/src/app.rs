//! The icon and its menu, the same on both systems; `mac.rs` and `win.rs`
//! run the event loop and do the few things that differ.
//!
//!   Sharing this computer                 what the server is doing
//!   Address: 192.168.1.20                 where viewers connect
//!   Allow Screen Recording…               (macOS, until it's allowed)
//!   ─────
//!   ✓ Share this computer                 the switch
//!   Open the web client
//!   Connect a phone…                      (a QR code for the phone app)
//!   Copy the AI agent address             (MCP's address, for agents)
//!   ─────
//!   ✓ Full access (lock screen, Ctrl+Alt+Del)…   (Windows)
//!   ✓ Open at sign-in
//!   Show the log
//!   ─────
//!   Quit CollabVNC Server

use std::cell::RefCell;

use anyhow::Result;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::ctl::{local_address, Ctl, Status};
use crate::icon::Look;
use crate::os;

pub struct App {
    ctl: Ctl,
    tray: TrayIcon,
    menu: Menu,
    /// macOS: "Allow Screen Recording…" and the like, in the menu while a
    /// permission is missing; and which one it asks for.
    allow: MenuItem,
    allow_for: Option<&'static str>,
    status: MenuItem,
    address: MenuItem,
    share: CheckMenuItem,
    web: MenuItem,
    phone: MenuItem,
    token: Option<MenuItem>,
    #[cfg(windows)]
    full: CheckMenuItem,
    login: CheckMenuItem,
    log: MenuItem,
    quit: MenuItem,
    look: Look,
    shown: Option<Status>,
}

thread_local! {
    /// The app, on the main thread (menu items aren't `Send`).
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn icon(look: Look) -> Icon {
    #[cfg(target_os = "macos")]
    let img = crate::icon::menu_bar(look);
    #[cfg(windows)]
    let img = crate::icon::notification_area(look);
    // macOS draws it at 2 px per point (sharp on Retina); Windows ignores it.
    Icon::from_rgba_with_scale(img.rgba, img.w, img.h, 2.0).expect("the icon is a valid image")
}

fn look_of(s: &Status) -> Look {
    match s {
        Status::Sharing => Look::Sharing,
        Status::Off => Look::Off,
        Status::Starting | Status::Waiting(_) | Status::Problem(_) => Look::Attention,
    }
}

fn status_text(s: &Status) -> String {
    match s {
        Status::Sharing => "Sharing this computer".into(),
        Status::Starting => "Starting…".into(),
        Status::Off => "Not sharing".into(),
        Status::Problem(p) => format!("Not sharing: {p}"),
        Status::Waiting(w) => {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect(),
                None => String::new(),
            }
        }
    }
}

/// Make the icon and start sharing (if it was on), on the main thread with
/// its event loop about to run.
pub fn start(mut ctl: Ctl) -> Result<()> {
    if ctl.wants_sharing() {
        if ctl.needs_password() && !ask_password(&ctl) {
            ctl.set_sharing(false);
        } else {
            ctl.start();
        }
    }
    let status = MenuItem::new("Starting…", false, None);
    let address = MenuItem::new(address_text(&ctl), false, None);
    let share = CheckMenuItem::new("Share this computer", true, ctl.wants_sharing(), None);
    let web = MenuItem::new("Open the web client", true, None);
    let phone = MenuItem::new("Connect a phone…", true, None);
    let token = Some(MenuItem::new("Copy the AI agent address", true, None));
    #[cfg(windows)]
    let full = CheckMenuItem::new("Full access (lock screen, Ctrl+Alt+Del)…", true, ctl.service, None);
    let login = CheckMenuItem::new("Open at sign-in", true, os::login_item(), None);
    let log = MenuItem::new("Show the log", true, None);
    let quit = MenuItem::new("Quit CollabVNC Server", true, None);

    let menu = Menu::new();
    menu.append_items(&[&status, &address, &PredefinedMenuItem::separator(), &share, &web, &phone])?;
    if let Some(t) = &token {
        menu.append(t)?;
    }
    menu.append(&PredefinedMenuItem::separator())?;
    #[cfg(windows)]
    menu.append(&full)?;
    menu.append_items(&[&login, &log, &PredefinedMenuItem::separator(), &quit])?;

    let look = look_of(&ctl.status());
    let allow = MenuItem::new("Allow…", true, None);
    let builder = TrayIconBuilder::new().with_menu(Box::new(menu.clone())).with_tooltip("CollabVNC Server");
    // macOS: a template image, which the menu bar colours to match itself.
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(icon(look));
    #[cfg(windows)]
    let builder = builder.with_icon(icon(look));
    let tray = builder.build()?;

    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|e: MenuEvent| on_menu(e.id))));
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            ctl,
            tray,
            menu,
            allow,
            allow_for: None,
            status,
            address,
            share,
            web,
            phone,
            token,
            #[cfg(windows)]
            full,
            login,
            log,
            quit,
            look,
            shown: None,
        })
    });
    tick();
    Ok(())
}

fn address_text(_ctl: &Ctl) -> String {
    match local_address() {
        Some(ip) => format!("Address: {ip}"),
        None => format!("Address: {}", os::host_name().unwrap_or_else(|| "this computer".into())),
    }
}

/// macOS: the installer asked for a password; ask for it now. False if the
/// person cancelled.
fn ask_password(ctl: &Ctl) -> bool {
    loop {
        let Some(pw) = os::ask_password() else { return false };
        match ctl.set_password(&pw) {
            Ok(()) => return true,
            Err(e) => os::alert("The password wasn't set", &format!("{e:#}")),
        }
    }
}

/// Every second, on the main thread: follow the server and update the menu.
pub fn tick() {
    APP.with(|a| {
        // Busy (a menu action is running): the next tick catches up.
        let Ok(mut a) = a.try_borrow_mut() else { return };
        let Some(app) = a.as_mut() else { return };
        app.ctl.tick();
        let mut s = app.ctl.status();
        // macOS: running, but without a permission it can't share.
        let missing = if matches!(s, Status::Sharing | Status::Starting) { os::missing_permissions() } else { Vec::new() };
        if !missing.is_empty() {
            s = Status::Waiting(format!("needs {} permission", missing.join(" and ")));
        }
        let first = missing.first().copied();
        // Screen Recording just allowed: start the server again to use it.
        if app.allow_for == Some("Screen Recording") && !missing.contains(&"Screen Recording") {
            app.ctl.restart();
        }
        if first != app.allow_for {
            if app.allow_for.is_some() {
                let _ = app.menu.remove(&app.allow);
            }
            if let Some(what) = first {
                app.allow.set_text(format!("Allow {what}…"));
                let _ = app.menu.insert(&app.allow, 2);
            }
            app.allow_for = first;
        }
        if app.shown.as_ref() != Some(&s) {
            app.status.set_text(status_text(&s));
            app.address.set_text(address_text(&app.ctl));
            let _ = app.tray.set_tooltip(Some(format!("CollabVNC Server: {}", status_text(&s))));
            let look = look_of(&s);
            if look != app.look {
                #[cfg(target_os = "macos")]
                let _ = app.tray.set_icon_templated(Some(icon(look)));
                #[cfg(windows)]
                let _ = app.tray.set_icon(Some(icon(look)));
                app.look = look;
            }
            app.shown = Some(s);
        }
        app.share.set_checked(app.ctl.wants_sharing());
        #[cfg(windows)]
        app.full.set_checked(app.ctl.service);
    });
}

fn on_menu(id: MenuId) {
    // Things that open dialogs run after the app is put back, so a dialog's
    // own run loop can't find it borrowed.
    let mut after: Option<Box<dyn FnOnce()>> = None;
    APP.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return };
        let Some(app) = a.as_mut() else { return };
        if id == *app.share.id() {
            let on = !app.ctl.wants_sharing();
            if on && app.ctl.needs_password() {
                app.share.set_checked(false);
                after = Some(Box::new(|| {
                    let ok = APP.with(|a| a.borrow().as_ref().map(|app| ask_password(&app.ctl)));
                    if ok == Some(true) {
                        APP.with(|a| {
                            if let Some(app) = a.borrow_mut().as_mut() {
                                app.ctl.set_sharing(true);
                            }
                        });
                    }
                    tick();
                }));
            } else {
                app.ctl.set_sharing(on);
            }
        } else if id == *app.allow.id() {
            if let Some(what) = app.allow_for {
                os::request_permission(what);
            }
        } else if id == *app.web.id() {
            os::open_url(&format!("http://localhost:{}/", app.ctl.web_port));
        } else if id == *app.phone.id() {
            // The server's pairing page: a QR code the phone app scans.
            os::open_url(&format!("http://localhost:{}/pair", app.ctl.web_port));
        } else if app.token.as_ref().is_some_and(|t| id == *t.id()) {
            if app.ctl.mcp_on() {
                let url = format!(
                    "http://{}:{}/mcp",
                    local_address().unwrap_or_else(|| "this-computer".into()),
                    app.ctl.web_port
                );
                os::copy_text(&url);
                let how = if app.ctl.has_password() {
                    "with the server's password, in the header Authorization: Bearer <password>"
                } else {
                    "no password needed"
                };
                os::notify("The AI agent address is copied", &format!("Agents connect to {url}: {how}."));
            } else {
                os::alert(
                    "AI agents are off",
                    "AI agent access (MCP) is off for this server. Turn it on in a CollabVNC client's \
                     Settings → Modules, or start the server with --mcp.",
                );
            }
        } else if id == *app.login.id() {
            let on = !os::login_item();
            if let Err(e) = os::set_login_item(on, &app.ctl) {
                os::alert("Couldn't change that", &format!("{e:#}"));
            }
            app.login.set_checked(os::login_item());
        } else if id == *app.log.id() {
            os::open_file(&app.ctl.log_path());
        } else if id == *app.quit.id() {
            app.ctl.quit();
            os::quit();
        } else {
            #[cfg(windows)]
            if id == *app.full.id() {
                let on = !app.ctl.service;
                app.full.set_checked(app.ctl.service);
                after = Some(Box::new(move || {
                    if !on || os::confirm_full_access() {
                        APP.with(|a| {
                            if let Some(app) = a.borrow_mut().as_mut() {
                                app.ctl.set_full_access(on);
                            }
                        });
                    }
                }));
            }
        }
    });
    if let Some(f) = after {
        f();
    }
    tick();
}
