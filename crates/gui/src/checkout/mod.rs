//! The store browser (docs/shop-design.md §4.13): the stores' own pages in WebKitGTK, where you sign
//! in (once per store; the profile persists in `~/.local/share/atmosify/store-web/`) and pay on the
//! store's page; Atmosify never sees it. Two homes share the code here:
//!
//! - **The Store tab's panel** (`embed`): the page is an X11 child of the app window, which is why
//!   the app runs through XWayland when it can (no foreign widget can live in a Wayland window).
//! - **The checkout window** (`atmosify-gui --checkout`, this module's `run`): a window of its own,
//!   the fallback when the app window can't host the panel.
//!
//! - Commands arrive on stdin from the Store tab, one JSON line each:
//!   `{"open": URL, "want": ID, "make": "atmos", "slider": 1.0}`.
//! - Downloads are saved to the shop's `incoming/`, then filed with their Want and recipe; the
//!   GUI's runner renders them. Each one is recorded in the shop's `downloads.json`, so the Store
//!   tab can show it.
//! - Prices on pages with a reader (Beatport) are recorded in `prices.json`.

pub(crate) mod embed;
mod pages;

use std::io::BufRead;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use atmosify_shop::wants::Recipe;
use atmosify_shop::{Make, Outcome, Shop, downloads, prices, store};
use gtk::prelude::*;
use serde::Deserialize;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::unix::WindowExtUnix;
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebView, WebViewBuilder, WebViewBuilderExtUnix};

/// A command from the Store tab.
#[derive(Debug, Clone, Deserialize)]
struct Cmd {
    open: String,
    want: Option<u64>,
    make: Option<Make>,
    slider: Option<f32>,
}

#[derive(Debug)]
enum UserEvent {
    Open(Cmd),
    /// Bring the window up (a second Buy while it is open).
    Raise,
}

/// What the browser is buying for: the Want behind the current page, and the recipe.
pub(crate) struct Current {
    pub want: Option<u64>,
    pub recipe: Recipe,
}

thread_local! {
    /// Store pages with a price reader that finished loading, and when.
    static READ: std::cell::RefCell<Vec<(String, Instant)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The store browser's profile (cookies: stores remember you), next to the shop's state.
pub(crate) fn web_context(shop: &Shop) -> Result<WebContext> {
    let web_dir = shop.home.state.parent().context("no data directory")?.join("store-web");
    std::fs::create_dir_all(&web_dir)?;
    Ok(WebContext::new(Some(web_dir)))
}

/// A store browser: downloads go to the shop (with the current Want and recipe), checkout popups
/// open as windows, and pages with a price reader are queued for `read_prices`. `on_url` hears
/// each new address.
pub(crate) fn builder<'a>(ctx: &'a mut WebContext, shop: Arc<Shop>, current: Arc<Mutex<Current>>, on_url: impl Fn(&str) + 'static) -> WebViewBuilder<'a> {
    let pending: Arc<Mutex<Vec<(String, u64)>>> = Arc::default();
    let (p1, p2) = (pending.clone(), pending);
    let (s1, c1, s2, c2) = (shop.clone(), current.clone(), shop, current);
    WebViewBuilder::new_with_web_context(ctx)
        .with_download_started_handler(move |url, path| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "download".into());
            let dir = s1.home.file("incoming");
            let _ = std::fs::create_dir_all(&dir);
            let dest = atmosify_shop::unzip::unique(&dir.join(atmosify_shop::library::component(&name)));
            let want = c1.lock().unwrap().want;
            match downloads::start(&s1.home, &url, &name, dest.clone(), want) {
                Ok(id) => p1.lock().unwrap().push((url, id)),
                Err(e) => tracing::warn!("recording a download: {e:#}"),
            }
            *path = dest;
            true
        })
        .with_download_completed_handler(move |url, path, ok| {
            let Some(id) = p2.lock().unwrap().iter().rev().find(|(u, _)| *u == url).map(|(_, id)| *id) else { return };
            finished(&s2, &c2, id, &url, path, ok);
        })
        // Checkout popups (PayPal and the like) open as real windows.
        .with_new_window_req_handler(|_, _| NewWindowResponse::Allow)
        .with_on_page_load_handler(move |ev, url| {
            if url.is_empty() {
                return;
            }
            if matches!(ev, PageLoadEvent::Finished) && pages::reader_for(&url).is_some() {
                READ.with(|r| r.borrow_mut().push((url.clone(), Instant::now())));
            }
            on_url(&url);
        })
}

/// Read prices off pages that have settled (Beatport renders client-side): call it now and then.
pub(crate) fn read_prices(webview: &WebView, shop: &Arc<Shop>) {
    let due: Vec<String> = READ.with(|r| {
        let mut r = r.borrow_mut();
        let (due, wait): (Vec<_>, Vec<_>) = r.drain(..).partition(|(_, at)| at.elapsed() >= Duration::from_millis(1200));
        *r = wait;
        due.into_iter().map(|(u, _)| u).collect()
    });
    for url in due {
        let Some(js) = pages::reader_for(&url) else { continue };
        let s = shop.clone();
        let _ = webview.evaluate_script_with_callback(js, move |r| record_prices(&s, &url, &r));
    }
}

/// `atmosify-gui --checkout [JSON command]`: the first page comes as an argument, later ones on stdin.
pub fn run(first: Option<String>) -> Result<()> {
    gtk::glib::set_prgname(Some("atmosify"));
    let shop = Arc::new(Shop::open()?);
    let first: Option<Cmd> = first.map(|j| serde_json::from_str(&j)).transpose().context("checkout command")?;
    let current = Arc::new(Mutex::new(Current {
        want: first.as_ref().and_then(|c| c.want),
        recipe: Recipe { make: first.as_ref().and_then(|c| c.make).unwrap_or(shop.cfg.render.make), slider: first.as_ref().and_then(|c| c.slider).unwrap_or(shop.cfg.render.slider) },
    }));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    // Commands from the Store tab; stdin closing (the GUI quit) leaves the window as it is.
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            match serde_json::from_str::<Cmd>(&line) {
                Ok(c) => {
                    let _ = proxy.send_event(UserEvent::Open(c));
                    let _ = proxy.send_event(UserEvent::Raise);
                }
                Err(e) => tracing::warn!("checkout command {line:?}: {e}"),
            }
        }
    });

    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_application_prefer_dark_theme(true);
    }
    let window = WindowBuilder::new()
        .with_title("Atmosify · Checkout")
        .with_inner_size(LogicalSize::new(1180.0, 900.0))
        .build(&event_loop)
        .context("opening the checkout window")?;
    let vbox = window.default_vbox().context("no GTK box")?;

    // Toolbar: back, forward, reload, the page's real address and padlock, open in browser.
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    for m in [4, 6] {
        toolbar.set_margin_top(m - 2);
        toolbar.set_margin_start(m);
        toolbar.set_margin_end(m);
    }
    let back = gtk::Button::from_icon_name(Some("go-previous-symbolic"), gtk::IconSize::Button);
    let fwd = gtk::Button::from_icon_name(Some("go-next-symbolic"), gtk::IconSize::Button);
    let reload = gtk::Button::from_icon_name(Some("view-refresh-symbolic"), gtk::IconSize::Button);
    let lock = gtk::Image::from_icon_name(Some("channel-secure-symbolic"), gtk::IconSize::Button);
    let address = gtk::Label::new(Some(""));
    address.set_xalign(0.0);
    address.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    address.set_selectable(true);
    let hint = gtk::Label::new(Some("Buy the lossless download here; it goes straight into Atmosify."));
    hint.style_context().add_class("dim-label");
    let external = gtk::Button::with_label("Open in browser");
    toolbar.pack_start(&back, false, false, 0);
    toolbar.pack_start(&fwd, false, false, 0);
    toolbar.pack_start(&reload, false, false, 0);
    toolbar.pack_start(&lock, false, false, 4);
    toolbar.pack_start(&address, true, true, 0);
    toolbar.pack_end(&external, false, false, 0);
    toolbar.pack_end(&hint, false, false, 8);
    vbox.pack_start(&toolbar, false, false, 0);

    let mut ctx = web_context(&shop)?;
    let store_url = Arc::new(Mutex::new(String::new()));
    let (addr, lock_icon, url_now) = (address.clone(), lock.clone(), store_url.clone());
    let first_url = first.as_ref().map(|c| c.open.clone()).unwrap_or_else(|| "https://bandcamp.com/".into());
    let webview = builder(&mut ctx, shop.clone(), current.clone(), move |url| {
        addr.set_text(url);
        lock_icon.set_from_icon_name(Some(if url.starts_with("https://") { "channel-secure-symbolic" } else { "channel-insecure-symbolic" }), gtk::IconSize::Button);
        *url_now.lock().unwrap() = url.to_string();
    })
    .with_url(first_url)
        .build_gtk(vbox)
        .context("creating the store browser")?;
    let webview = Rc::new(webview);
    {
        let w = webview.clone();
        back.connect_clicked(move |_| {
            let _ = w.evaluate_script("history.back()");
        });
        let w = webview.clone();
        fwd.connect_clicked(move |_| {
            let _ = w.evaluate_script("history.forward()");
        });
        let w = webview.clone();
        reload.connect_clicked(move |_| {
            let _ = w.reload();
        });
        let u = store_url.clone();
        external.connect_clicked(move |_| {
            let u = u.lock().unwrap().clone();
            if u.starts_with("https://") {
                let _ = std::process::Command::new("xdg-open").arg(u).spawn();
            }
        });
        // Read prices off store pages once they've settled (Beatport renders client-side).
        let (w, s) = (webview.clone(), shop.clone());
        gtk::glib::timeout_add_local(Duration::from_millis(500), move || {
            read_prices(&w, &s);
            gtk::glib::ControlFlow::Continue
        });
    }
    vbox.show_all();

    let mut closing: Option<Instant> = None;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(500));
        match event {
            Event::UserEvent(UserEvent::Open(c)) => {
                {
                    let mut cur = current.lock().unwrap();
                    cur.want = c.want;
                    cur.recipe = Recipe { make: c.make.unwrap_or(cur.recipe.make), slider: c.slider.unwrap_or(cur.recipe.slider) };
                }
                if c.open.starts_with("https://") {
                    let _ = webview.load_url(&c.open);
                }
                if closing.take().is_some() {
                    window.set_visible(true);
                }
            }
            Event::UserEvent(UserEvent::Raise) => {
                window.set_visible(true);
                window.set_focus();
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                if downloads::busy(&shop.home) {
                    // Let the download finish and be filed; then go.
                    window.set_visible(false);
                    closing = Some(Instant::now());
                } else {
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::NewEvents(_) if closing.is_some() && !downloads::busy(&shop.home) => *control_flow = ControlFlow::Exit,
            _ => {}
        }
    });
}

/// A download ended: file it on a worker thread (the GUI's runner renders it).
pub(crate) fn finished(shop: &Arc<Shop>, current: &Arc<Mutex<Current>>, id: u64, url: &str, path: Option<std::path::PathBuf>, ok: bool) {
    let rec = downloads::load(&shop.home).ok().and_then(|d| d.items.into_iter().find(|x| x.id == id));
    let Some(rec) = rec else { return };
    let path = path.unwrap_or(rec.path.clone());
    if !ok {
        let _ = std::fs::remove_file(&path);
        let _ = downloads::set(&shop.home, id, "failed", "the download didn't finish");
        return;
    }
    let _ = downloads::set(&shop.home, id, "importing", "");
    let (shop, recipe, url) = (shop.clone(), current.lock().unwrap().recipe, url.to_string());
    std::thread::spawn(move || {
        let log: atmosify_shop::Log = Arc::new(|e| tracing::info!("{e:?}"));
        let outs = shop.import_download(&path, rec.want, recipe, &log);
        let (state, note) = match outs.first() {
            Some(Outcome::Filed { .. }) | Some(Outcome::Duplicate { .. }) => ("filed", outs.iter().map(|o| o.describe()).collect::<Vec<_>>().join("; ")),
            Some(o @ Outcome::Rejected { .. }) if url.contains("beatport") => {
                ("not used", format!("{}. Beatport sells the MP3 by default: add the FLAC/WAV upgrade to the purchase, then download that", o.describe()))
            }
            Some(o) => ("not used", o.describe()),
            None => ("failed", "couldn't file it (see the log)".to_string()),
        };
        let _ = downloads::set(&shop.home, id, state, &note);
    });
}

/// A page reader's result: remember the prices for later searches.
pub(crate) fn record_prices(shop: &Shop, url: &str, result: &str) {
    let Some(store_id) = pages::store_for(url) else { return };
    let now = store::now();
    let seen: Vec<_> = pages::parse(result).into_iter().filter_map(|i| i.seen(store_id, now)).collect();
    if !seen.is_empty()
        && let Err(e) = prices::record(&shop.home, seen)
    {
        tracing::warn!("recording prices: {e:#}");
    }
}
