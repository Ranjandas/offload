use adw::prelude::*;
use tracing_subscriber::EnvFilter;

const APP_ID: &str = offload_core::APP_ID;
const GRESOURCE_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/offload.gresource"));

fn main() -> gtk::glib::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let resource = gtk::gio::Resource::from_data(&gtk::glib::Bytes::from_static(GRESOURCE_BYTES))
        .expect("Failed to load embedded GResource bundle");
    gtk::gio::resources_register(&resource);

    let app = adw::Application::builder().application_id(APP_ID).build();

    app.connect_activate(|app| {
        let builder = gtk::Builder::from_resource("/io/github/ranjandas/Offload/ui/window.ui");
        let window: adw::ApplicationWindow = builder
            .object("window")
            .expect("window object missing from window.ui");
        window.set_application(Some(app));
        window.present();
    });

    app.run()
}
