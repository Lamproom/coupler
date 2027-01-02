//! `coupler`: the device daemon, the CLI and the waybar modules.

mod alerts;
mod calls;
mod camera;
mod cli;
mod daemon;
mod dbus;
mod deck;
mod drives;
mod flush;
mod follow;
mod handles;
mod hci;
mod hid;
mod lights;
mod lock_guard;
mod mm700;
mod notify;
mod pair;
mod phones;
mod scenes;
mod system;
mod tuning;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `coupler devices | head` should end quietly. The daemon keeps Rust's
    // ignored SIGPIPE: a drawer or bar that goes away must not kill it.
    if !matches!(args.first().map(String::as_str), Some("daemon")) {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    let code = match cli::run(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("coupler: {e:#}");
            1
        }
    };
    std::process::exit(code);
}
