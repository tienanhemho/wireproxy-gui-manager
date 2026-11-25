#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod logging;
mod services;
mod ui;

use services::auto_connect_service::AutoConnectService;
use services::geoip_service::GeoIPService;
use services::profile_service::ProfileService;
use services::state_service::{StateService, STATE_FILE};
use services::wireproxy_service::WireProxyService;
use ui::main_window::{viewport_options, MainWindow};

fn main() -> eframe::Result<()> {
    logging::init_logging();

    let state_service = StateService::new(STATE_FILE);
    let logging_enabled = state_service.with_state(|s| s.logging_enabled);
    logging::set_logging_enabled(logging_enabled);

    let profile_service = ProfileService::new(state_service.clone());
    let wireproxy_service = WireProxyService::new(state_service.clone());
    let geoip_service = GeoIPService::new();
    let auto_connect_service =
        AutoConnectService::new(state_service.clone(), wireproxy_service.clone());

    let options = viewport_options();
    eframe::run_native(
        "WireProxy GUI Manager",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(MainWindow::new(
                state_service,
                profile_service,
                wireproxy_service,
                geoip_service,
                auto_connect_service,
            )))
        }),
    )
}
