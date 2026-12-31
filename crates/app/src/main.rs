mod application;
mod import_bar;
mod media_grid;
mod sidebar;
mod window;

fn main() -> gtk::glib::ExitCode {
    application::run()
}
