#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    battery_health_checker_lib::run();
}
