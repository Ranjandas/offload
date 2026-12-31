mod application;
mod media_grid;
mod sidebar;
mod window;

fn main() -> gtk::glib::ExitCode {
    application::run()
}
