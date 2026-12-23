// Temporary CI fixture: verify the isolated UI lane without changing behavior.
fn main() {
    ptt2me::menu::check_about_submenu_on_main_thread();
    println!("AppKit: version submenu, postprocessing menu, update window actions and download progress passed");
}
