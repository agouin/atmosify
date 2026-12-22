//! The Store tab's browser panel: the stores' own pages, embedded in the app window as an X11
//! child (WebKitGTK through wry). The app runs through XWayland for this when it can; on a window
//! that isn't X11, `Browser::new` fails and the Store tab opens the checkout window instead.
//!
//! The page lives in a borderless GTK popup window that is reparented into the app window (an
//! ordinary GTK toplevel keeps its frame clock, so WebKit paints, once GTK is told not to wait for
//! the compositor, which ignores child windows; wry's own X11-child wrapper,
//! a foreign GDK window, has none and stays black). The Store tab `place`s it over the panel's
//! rect each frame it's shown; `end_frame` hides it otherwise and pumps GTK (the app's frame loop
//! is GTK's main loop here); clicks move the keyboard between the page and the app.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use atmosify_shop::Shop;
use atmosify_shop::wants::Recipe;
use eframe::egui;
use gtk::prelude::*;
use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use wry::{WebContext, WebView, WebViewBuilderExtUnix, WebViewExtUnix};

use super::{Current, builder, read_prices, web_context};

const WELCOME: &str = include_str!("welcome.html");

pub struct Browser {
    webview: WebView,
    _ctx: WebContext,
    /// The popup window holding the page, and its X window (a child of the app window).
    window: gtk::Window,
    xid: u64,
    shop: Arc<Shop>,
    current: Arc<Mutex<Current>>,
    url: Arc<Mutex<String>>,
    visible: bool,
    placed: bool,
    rect: Option<[i32; 4]>,
    x: XConn,
    app_window: u64,
}

impl Browser {
    /// The panel, as a child of the app window (which must be X11).
    pub fn new(frame: &eframe::Frame, shop: Arc<Shop>, recipe: Recipe) -> Result<Browser> {
        let parent = match frame.window_handle().context("the app window's handle")?.as_raw() {
            RawWindowHandle::Xlib(h) => h.window,
            _ => bail!("the app window isn't an X11 window (the panel needs XWayland)"),
        };
        if !gtk::is_initialized() {
            gtk::init().context("starting GTK")?;
        }
        // wry assumes GDK is on X11 too (it panics otherwise).
        if gtk::gdk::Display::default().and_then(|d| d.downcast::<gdkx11::X11Display>().ok()).is_none() {
            bail!("GTK isn't on X11 (set GDK_BACKEND=x11)");
        }
        if let Some(s) = gtk::Settings::default() {
            s.set_gtk_application_prefer_dark_theme(true);
        }
        let x = XConn::open().context("opening an X connection")?;
        let current = Arc::new(Mutex::new(Current { want: None, recipe }));
        let url = Arc::new(Mutex::new(String::new()));
        let mut ctx = web_context(&shop)?;
        let window = gtk::Window::new(gtk::WindowType::Popup);
        window.set_decorated(false);
        window.set_default_size(640, 480);
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&vbox);
        let u = url.clone();
        let webview = builder(&mut ctx, shop.clone(), current.clone(), move |s| *u.lock().unwrap() = s.to_string())
            .with_html(WELCOME)
            .build_gtk(&vbox)
            .context("creating the store browser")?;
        window.realize();
        let xwin = window.window().and_then(|w| w.downcast::<gdkx11::X11Window>().ok()).context("the page's X window")?;
        // The compositor only reports drawn frames for top-level windows: inside the app window,
        // GTK would wait for the first one forever and the page would stay black.
        xwin.set_frame_sync_enabled(false);
        let xid = xwin.xid();
        window.show_all();
        // Into the app window, hidden until the Store tab places it.
        x.unmap(xid);
        x.reparent(xid, parent);
        // A click in the page takes the keyboard (nothing else gives a child window X focus).
        let x2 = x.clone();
        webview.webview().connect_button_press_event(move |_, _| {
            x2.focus(xid);
            gtk::glib::Propagation::Proceed
        });
        Ok(Browser { webview, _ctx: ctx, window, xid, shop, current, url, visible: false, placed: false, rect: None, x, app_window: parent })
    }

    /// Show a store page, bought for `want` with `recipe`.
    pub fn open(&mut self, url: &str, want: Option<u64>, recipe: Recipe) {
        {
            let mut c = self.current.lock().unwrap();
            c.want = want;
            c.recipe = recipe;
        }
        let _ = self.webview.load_url(url);
    }

    /// The page's address (empty on the welcome page).
    pub fn url(&self) -> String {
        let u = self.url.lock().unwrap().clone();
        if u.starts_with("http") { u } else { String::new() }
    }

    pub fn back(&self) {
        let _ = self.webview.evaluate_script("history.back()");
    }

    pub fn forward(&self) {
        let _ = self.webview.evaluate_script("history.forward()");
    }

    pub fn reload(&self) {
        let _ = self.webview.reload();
    }

    /// Draw the page over `rect` (points) this frame.
    pub fn place(&mut self, rect: egui::Rect, pixels_per_point: f32) {
        self.placed = true;
        // X places windows in pixels, GTK sizes them in units of its own whole-number scale.
        let scale = self.window.scale_factor().max(1);
        let units = |points: f32| ((points * pixels_per_point).round() as i32 / scale).max(1);
        let (w, h) = (units(rect.width()), units(rect.height()));
        let r = [(rect.min.x * pixels_per_point).round() as i32, (rect.min.y * pixels_per_point).round() as i32, w * scale, h * scale];
        if self.rect != Some(r) {
            self.rect = Some(r);
            // GTK lays the page out at the new size; X places the window inside the app window.
            self.window.resize(w, h);
            self.x.move_resize(self.xid, r[0], r[1], r[2] as u32, r[3] as u32);
        }
        if !self.visible {
            self.visible = true;
            self.x.map(self.xid);
        }
    }

    /// Once per frame, after the UI: hide the page if it wasn't placed, run GTK, read prices.
    pub fn end_frame(&mut self) {
        if !self.placed && self.visible {
            self.visible = false;
            self.x.unmap(self.xid);
            self.x.focus(self.app_window);
        }
        self.placed = false;
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
        read_prices(&self.webview, &self.shop);
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The keyboard back to the app (a click outside the page).
    pub fn focus_app(&self) {
        self.x.focus(self.app_window);
    }
}

/// An Xlib connection of our own, for placing the page's window and moving keyboard focus.
#[derive(Clone)]
struct XConn(std::rc::Rc<XInner>);

struct XInner {
    xlib: x11_dl::xlib::Xlib,
    dpy: *mut x11_dl::xlib::Display,
}

impl XConn {
    fn open() -> Result<XConn> {
        let xlib = x11_dl::xlib::Xlib::open()?;
        let dpy = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
        if dpy.is_null() {
            bail!("XOpenDisplay failed");
        }
        Ok(XConn(std::rc::Rc::new(XInner { xlib, dpy })))
    }

    fn with(&self, f: impl FnOnce(&x11_dl::xlib::Xlib, *mut x11_dl::xlib::Display)) {
        let c = &self.0;
        f(&c.xlib, c.dpy);
        unsafe { (c.xlib.XFlush)(c.dpy) };
    }

    fn reparent(&self, w: u64, parent: u64) {
        self.with(|x, d| unsafe {
            (x.XReparentWindow)(d, w, parent, 0, 0);
        });
    }

    fn move_resize(&self, w: u64, px: i32, py: i32, width: u32, height: u32) {
        self.with(|x, d| unsafe {
            (x.XMoveResizeWindow)(d, w, px, py, width, height);
        });
    }

    fn map(&self, w: u64) {
        self.with(|x, d| unsafe {
            (x.XMapRaised)(d, w);
        });
    }

    fn unmap(&self, w: u64) {
        self.with(|x, d| unsafe {
            (x.XUnmapWindow)(d, w);
        });
    }

    fn focus(&self, w: u64) {
        self.with(|x, d| unsafe {
            (x.XSetInputFocus)(d, w, x11_dl::xlib::RevertToParent, x11_dl::xlib::CurrentTime);
        });
    }
}

impl Drop for XInner {
    fn drop(&mut self) {
        unsafe { (self.xlib.XCloseDisplay)(self.dpy) };
    }
}
