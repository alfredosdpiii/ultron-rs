use roam_server::backup::{BackupRestoreReport, ConflictAction, ConflictPreview, DeviceBackupSummary};
use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::path::Path;

pub fn select_device_interactive(
    devices: &[DeviceBackupSummary],
    stdin: &mut dyn BufRead,
    prompt_out: &mut dyn Write,
) -> Result<String, String> {
    if devices.is_empty() {
        return Err("no backup devices found at the specified source".to_owned());
    }
    writeln!(prompt_out, "Available backup devices:").map_err(|e| e.to_string())?;
    for (idx, dev) in devices.iter().enumerate() {
        writeln!(
            prompt_out,
            "  {}) {} ({} targets, {} bytes)",
            idx + 1,
            dev.device_id,
            dev.target_count,
            dev.total_bytes
        )
        .map_err(|e| e.to_string())?;
    }
    write!(prompt_out, "Select device [1-{} or device id]: ", devices.len()).map_err(|e| e.to_string())?;
    prompt_out.flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    stdin
        .read_line(&mut line)
        .map_err(|err| format!("failed to read device selection: {err}"))?;
    let trimmed = line.trim();
    if let Ok(num) = trimmed.parse::<usize>()
        && (1..=devices.len()).contains(&num)
    {
        return Ok(devices[num - 1].device_id.clone());
    }
    devices
        .iter()
        .find(|d| d.device_id == trimmed)
        .map(|d| d.device_id.clone())
        .ok_or_else(|| format!("invalid device selection: {trimmed:?}"))
}

pub fn format_preview_text(preview: &ConflictPreview) -> String {
    let mut out = String::new();
    let _ = writeln!(&mut out, "Restore preview for device {}", preview.device_id);
    if !preview.carry_over_hooks.is_empty() {
        let _ = writeln!(&mut out, "Carry-over hooks: {}", preview.carry_over_hooks.join(", "));
    }
    for entry in &preview.entries {
        let tag = match entry.action {
            ConflictAction::Add => "ADD",
            ConflictAction::Overwrite => "OVERWRITE",
            ConflictAction::Remove => "REMOVE",
            ConflictAction::CarryOver => "CARRY-OVER",
        };
        let _ = writeln!(&mut out, "  [{tag}] {}", entry.relative_path);
    }
    out
}

pub fn format_report_text(report: &BackupRestoreReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        &mut out,
        "Restored device {} into {} ({} files, {} bytes)",
        report.device_id,
        report.destination_dir.display(),
        report.files_restored,
        report.bytes_restored
    );
    if !report.hook_execution_order.is_empty() {
        let _ = writeln!(
            &mut out,
            "Carry-over hooks: {}",
            report.hook_execution_order.join(" -> ")
        );
    }
    if report.sign_in_recovery.requires_reauth {
        let _ = writeln!(
            &mut out,
            "Sign-in recovery: fresh owner sign-in required; policy locks re-gated"
        );
    }
    out
}

pub fn confirm_replace(
    preview: &ConflictPreview,
    dest_dir: &Path,
    stdin: &mut dyn BufRead,
    prompt_out: &mut dyn Write,
) -> Result<(), String> {
    write!(prompt_out, "{}", format_preview_text(preview)).map_err(|e| e.to_string())?;
    write!(prompt_out, "Replace existing data in {}? [y/N]: ", dest_dir.display()).map_err(|e| e.to_string())?;
    prompt_out.flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    stdin
        .read_line(&mut answer)
        .map_err(|_| "aborted by operator before activation".to_owned())?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Err("aborted by operator before activation".to_owned());
    }
    Ok(())
}
