#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    let mut opts = duskhope_app::desktop_options();
    opts.viewport = eframe::egui::ViewportBuilder::default().with_inner_size([1040.0, 660.0]).with_min_inner_size([760.0, 480.0]).with_title("DuskHope");
    duskhope_app::run(opts)
}
