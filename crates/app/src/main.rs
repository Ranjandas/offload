mod application;
mod import_bar;
mod media_grid;
mod preferences;
mod sidebar;
mod window;

fn main() -> gtk::glib::ExitCode {
    application::run()
}
