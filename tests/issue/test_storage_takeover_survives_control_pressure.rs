#[cfg(target_os = "linux")]
takeover_cases! {
    storage_takeover_survives_control_pressure, "pressure" {
        pressure_renews_both_slots => renew_both_slots,
        pressure_never_reads_output => never_read,
    }
}
