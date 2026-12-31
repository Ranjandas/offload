mod application;
mod sidebar;
mod window;

fn main() -> gtk::glib::ExitCode {
    application::run()
}
