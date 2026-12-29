//! `coupler-board`: Coupler's drawer, drawn from the daemon's snapshots,
//! opening from the bar like every Lamproom drawer.

#![cfg_attr(not(target_os = "linux"), allow(unused))]

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("coupler-board is the Linux (Wayland layer-shell) drawer");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod drawer;
#[cfg(target_os = "linux")]
mod drives_view;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod unlock_dialog;
#[cfg(target_os = "linux")]
mod wrap_box;

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    linux::main()
}
