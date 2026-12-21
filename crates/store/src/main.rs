//! `atmosify-store`: search the stores, buy on their own pages without leaving Atmosify, and get
//! each download atmosified and into the Player (docs/shop-design.md).
//!
//! One window, two panes. Left: Atmosify's page (search, prices, activity), served from the
//! `atmosify://` scheme. Right: the store's real website in an embedded WebKit browser with its
//! own persistent profile, so you sign in once per store; you pay on the store's page and
//! Atmosify never sees it. Downloads in the right pane go straight to the shop, which files them
//! under your music folder and renders them. Closing the window while a render runs keeps it
//! going in the background until the queue is done.
//!
//! `atmosify-store [--search QUERY] [--open URL] [--want ID]` (`--want`: downloads in the store
//! pane answer that Want, as after clicking its Buy)

mod app;
mod pages;

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use app::{App, Runner, UserEvent};
use atmosify_shop::Shop;
use gtk::prelude::*;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::unix::WindowExtUnix;
use tao::window::WindowBuilder;
use wry::http::{Request, Response};
use webkit2gtk::WebViewExt as _;
use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix};

thread_local! {
    /// Store pages that finished loading and have a price reader.
    static READ: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

const UI_HTML: &str = include_str!("ui.html");
const WELCOME_HTML: &str = include_str!("welcome.html");
/// The store pane's start page (served by the store context's own tiny scheme).
pub const WELCOME_URL: &str = "atmosify-welcome://start";

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let mut args = std::env::args().skip(1);
    let (mut initial_search, mut initial_url, mut want) = (None, None, None);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--search" => initial_search = args.next(),
            "--open" => initial_url = args.next(),
            "--want" => want = args.next().and_then(|w| w.parse::<u64>().ok()),
            "-h" | "--help" => {
                println!("atmosify-store [--search QUERY] [--open URL] [--want ID]");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument {other} (try --help)"),
        }
    }

    // The window's WM class / Wayland app id, matching atmosify-store.desktop.
    gtk::glib::set_prgname(Some("atmosify-store"));
    let shop = Shop::open()?;
    let token = blake3::hash(format!("{:?}{}", Instant::now(), std::process::id()).as_bytes()).to_hex()[..32].to_string();
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let app = Arc::new(App::new(shop, token.clone(), event_loop.create_proxy()));
    *app.current_want.lock().unwrap() = want;

    // Render here unless another Atmosify inbox already does.
    let stop = Arc::new(AtomicBool::new(false));
    let runner = start_runner(&app, &stop);

    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_application_prefer_dark_theme(true);
    }
    let window = WindowBuilder::new()
        .with_title("Atmosify Store")
        .with_inner_size(LogicalSize::new(1480.0, 940.0))
        .build(&event_loop)
        .context("opening the window")?;
    let vbox = window.default_vbox().context("no GTK box")?;
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let right = gtk::Box::new(gtk::Orientation::Vertical, 0);
    paned.pack1(&left, true, false);
    paned.pack2(&right, true, false);
    paned.set_position(600);
    vbox.pack_start(&paned, true, true, 0);

    // ── Left: Atmosify's page, on its own context with the internal API ────────────────────
    let mut ui_ctx = WebContext::new(None);
    let init = format!(
        "window.ATMOSIFY = {{ token: {}, search: {} }};",
        serde_json::to_string(&token)?,
        serde_json::to_string(&initial_search)?
    );
    let api_app = app.clone();
    let ui_proxy = app.proxy.clone();
    let ui = WebViewBuilder::new_with_web_context(&mut ui_ctx)
        .with_initialization_script(init)
        .with_asynchronous_custom_protocol("atmosify".into(), move |_id, req: Request<Vec<u8>>, responder| {
            let app = api_app.clone();
            let uri = req.uri().clone();
            // Same origin as the page (atmosify://app/), so no CORS: the API is under /api/.
            let (path, query) = (uri.path().trim_start_matches('/').to_string(), uri.query().unwrap_or("").to_string());
            let Some(path) = path.strip_prefix("api/").map(str::to_string) else {
                return responder.respond(page(UI_HTML));
            };
            // Searches take a second or two: off the GTK thread.
            std::thread::spawn(move || {
                let q = app::parse_query(&query);
                let body = match app.api(&path, &q) {
                    Ok(v) => serde_json::json!({ "ok": true, "data": v }),
                    Err(e) => serde_json::json!({ "ok": false, "error": format!("{e:#}") }),
                };
                responder.respond(Response::builder().header("Content-Type", "application/json").body(serde_json::to_vec(&body).unwrap_or_default()).unwrap());
            });
        })
        .with_url("atmosify://app/")
        .with_on_page_load_handler(|ev, url| tracing::debug!("store page {}: {url}", if matches!(ev, PageLoadEvent::Started) { "loading" } else { "loaded" }))
        .with_navigation_handler(|url| url.starts_with("atmosify://"))
        .with_new_window_req_handler(move |url, _| {
            // A link from our page: show it in the store pane.
            if url.starts_with("https://") {
                let _ = ui_proxy.send_event(UserEvent::Navigate(url));
            }
            NewWindowResponse::Deny
        })
        .build_gtk(&left)
        .context("creating the Store page")?;

    // If WebKit's page process dies, say so and bring the page back.
    ui.webview().connect_web_process_terminated(|wv, reason| {
        tracing::warn!("the Store page's web process ended ({reason:?}); reloading it");
        wv.reload();
    });

    // ── Right: the stores' own pages, in a persistent profile, no access to the API ────────
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    toolbar.set_margin_start(6);
    toolbar.set_margin_end(6);
    toolbar.set_margin_top(4);
    toolbar.set_margin_bottom(4);
    let back = gtk::Button::from_icon_name(Some("go-previous-symbolic"), gtk::IconSize::Button);
    let fwd = gtk::Button::from_icon_name(Some("go-next-symbolic"), gtk::IconSize::Button);
    let reload = gtk::Button::from_icon_name(Some("view-refresh-symbolic"), gtk::IconSize::Button);
    let lock = gtk::Image::from_icon_name(Some("channel-secure-symbolic"), gtk::IconSize::Button);
    let address = gtk::Label::new(Some("Store pages open here"));
    address.set_xalign(0.0);
    address.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    address.set_selectable(true);
    let external = gtk::Button::with_label("Open in browser");
    toolbar.pack_start(&back, false, false, 0);
    toolbar.pack_start(&fwd, false, false, 0);
    toolbar.pack_start(&reload, false, false, 0);
    toolbar.pack_start(&lock, false, false, 4);
    toolbar.pack_start(&address, true, true, 0);
    toolbar.pack_end(&external, false, false, 0);
    right.pack_start(&toolbar, false, false, 0);
    // Next to the shop's state (~/.local/share/atmosify/store-web): cookies, so stores remember you.
    let web_dir = app.shop.home.state.parent().context("no data directory")?.join("store-web");
    std::fs::create_dir_all(&web_dir)?;
    let mut store_ctx = WebContext::new(Some(web_dir));
    let (dl_start, dl_done) = (app.clone(), app.clone());
    let (addr_label, lock_icon, url_app) = (address.clone(), lock.clone(), app.clone());
    let store = WebViewBuilder::new_with_web_context(&mut store_ctx)
        .with_custom_protocol("atmosify-welcome".into(), |_id, _req| page(WELCOME_HTML))
        .with_url(initial_url.clone().unwrap_or_else(|| WELCOME_URL.into()))
        .with_download_started_handler(move |url, path| {
            *path = dl_start.download_started(&url, path);
            true
        })
        .with_download_completed_handler(move |url, _path, ok| dl_done.download_finished(&url, ok))
        // Checkout popups (PayPal and the like) open as real windows.
        .with_new_window_req_handler(|_, _| NewWindowResponse::Allow)
        .with_on_page_load_handler(move |ev, url| {
            if matches!(ev, PageLoadEvent::Finished) && pages::reader_for(&url).is_some() {
                READ.with(|r| r.borrow_mut().push(url.clone()));
            }
            // A bare download URL leaves no page: keep showing the last real address.
            if matches!(ev, PageLoadEvent::Started | PageLoadEvent::Finished) && !url.is_empty() {
                let shown = if url.starts_with("atmosify-welcome:") { "Store pages open here".to_string() } else { url.clone() };
                addr_label.set_text(&shown);
                lock_icon.set_from_icon_name(Some(if url.starts_with("https://") { "channel-secure-symbolic" } else { "channel-insecure-symbolic" }), gtk::IconSize::Button);
                lock_icon.set_visible(url.starts_with("http"));
                *url_app.store_url.lock().unwrap() = url;
            }
        })
        .build_gtk(&right)
        .context("creating the store browser")?;
    let store = Rc::new(store);
    {
        // Read prices off store pages once they've settled (Beatport renders client-side).
        let (s, a) = (store.clone(), app.clone());
        gtk::glib::timeout_add_local(Duration::from_millis(1500), move || {
            for url in READ.with(|r| r.borrow_mut().drain(..).collect::<Vec<_>>()) {
                let Some(js) = pages::reader_for(&url) else { continue };
                let a = a.clone();
                let _ = s.evaluate_script_with_callback(js, move |r| a.prices_seen(&url, &r));
            }
            gtk::glib::ControlFlow::Continue
        });
    }
    {
        let s = store.clone();
        back.connect_clicked(move |_| {
            let _ = s.evaluate_script("history.back()");
        });
        let s = store.clone();
        fwd.connect_clicked(move |_| {
            let _ = s.evaluate_script("history.forward()");
        });
        let s = store.clone();
        reload.connect_clicked(move |_| {
            let _ = s.reload();
        });
        let a = app.clone();
        external.connect_clicked(move |_| {
            let u = a.store_url.lock().unwrap().clone();
            if u.starts_with("https://") {
                let _ = std::process::Command::new("xdg-open").arg(u).spawn();
            }
        });
    }
    paned.show_all();

    // ── Event loop ──────────────────────────────────────────────────────────────────────────
    let ui = Rc::new(ui);
    let mut closing: Option<Instant> = None;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(500));
        let _keep = &ui;
        match event {
            Event::UserEvent(UserEvent::Navigate(url)) => {
                let _ = store.load_url(&url);
            }
            Event::UserEvent(UserEvent::StoreBack) => {
                let _ = store.evaluate_script("history.back()");
            }
            Event::UserEvent(UserEvent::StoreForward) => {
                let _ = store.evaluate_script("history.forward()");
            }
            Event::UserEvent(UserEvent::StoreReload) => {
                let _ = store.reload();
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                if busy(&app) {
                    // Keep rendering what was bought; tell the user when it's done.
                    window.set_visible(false);
                    closing = Some(Instant::now());
                    atmosify_shop::notify(true, "Atmosify keeps going", "The Store window is closed; your purchases are still being atmosified. You'll be told when they're in the Player.");
                } else {
                    stop.store(true, Ordering::Relaxed);
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::NewEvents(_) if closing.is_some() && !busy(&app) => {
                stop.store(true, Ordering::Relaxed);
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                stop.store(true, Ordering::Relaxed);
                if let Some(h) = runner.lock().unwrap().take() {
                    let _ = h.join();
                }
            }
            _ => {}
        }
    });
}

/// Something bought is still on its way: a download, an import, or a queued/running render
/// that this window is doing.
fn busy(app: &Arc<App>) -> bool {
    if app.downloads.lock().unwrap().iter().any(|d| d.state == "downloading" || d.state == "importing") {
        return true;
    }
    *app.runner.lock().unwrap() == Runner::Here
        && atmosify_shop::queue::load(&app.shop.home).is_ok_and(|q| q.jobs.iter().any(|j| matches!(j.state, atmosify_shop::queue::JobState::Queued | atmosify_shop::queue::JobState::Running)))
}

/// Run the inbox and render loop on a thread, unless another Atmosify inbox holds them.
fn start_runner(app: &Arc<App>, stop: &Arc<AtomicBool>) -> Arc<Mutex<Option<std::thread::JoinHandle<()>>>> {
    let handle = Arc::new(Mutex::new(None));
    match app.shop.runner_lock() {
        Ok(Some(lock)) => drop(lock),
        Ok(None) => return handle,
        Err(e) => {
            tracing::warn!("runner lock: {e:#}");
            return handle;
        }
    }
    *app.runner.lock().unwrap() = Runner::Here;
    let (app2, stop2) = (app.clone(), stop.clone());
    let h = std::thread::Builder::new()
        .name("store-runner".into())
        .spawn(move || {
            let shop = Shop { home: app2.shop.home.clone(), cfg: app2.shop.cfg.clone() };
            if let Err(e) = shop.run(false, stop2, app2.log()) {
                tracing::warn!("inbox: {e:#}");
                *app2.runner.lock().unwrap() = Runner::Elsewhere;
            }
        })
        .ok();
    *handle.lock().unwrap() = h;
    handle
}

fn page(html: &'static str) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .header("Content-Type", "text/html; charset=utf-8")
        .header("Content-Security-Policy", "default-src 'self' atmosify: atmosify-welcome:; img-src https: data:; media-src https:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src atmosify:")
        .body(Cow::Borrowed(html.as_bytes()))
        .unwrap()
}
