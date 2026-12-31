use adw::prelude::*;
use tracing_subscriber::EnvFilter;

use crate::window;

const APP_ID: &str = offload_core::APP_ID;
const GRESOURCE_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/offload.gresource"));

pub fn run() -> gtk::glib::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let resource = gtk::gio::Resource::from_data(&gtk::glib::Bytes::from_static(GRESOURCE_BYTES))
        .expect("Failed to load embedded GResource bundle");
    gtk::gio::resources_register(&resource);

    let app = adw::Application::builder().application_id(APP_ID).build();

    app.connect_startup(|_| {
        load_css();
    });

    app.connect_activate(|app| {
        window::build_and_present(app);
    });

    app.set_accels_for_action("win.open-folder", &["<Primary>o"]);
    app.set_accels_for_action("win.preferences", &["<Primary>comma"]);
    app.set_accels_for_action("win.select-all", &["<Primary>a"]);
    app.set_accels_for_action("win.import", &["<Primary>i"]);

    app.run()
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/ranjandas/Offload/style.css");
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let icon_theme = gtk::IconTheme::for_display(&display);
        icon_theme.add_resource_path("/io/github/ranjandas/Offload/icons");
    }
}
