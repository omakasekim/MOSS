use crate::metrics::SystemMetrics;
use moss_ipc::PrivacyStatus;

pub fn format_status(status: &PrivacyStatus, metrics: SystemMetrics) -> String {
    let status = sanitize(status);
    format!(
        "CPU {}% MEM {}%   NET {}   PROXY {}   TOR {}   MESH {}   RADIO {}   KILL {}",
        percent(metrics.cpu_percent),
        percent(metrics.memory_percent),
        status.network,
        status.proxy,
        status.tor,
        status.mesh,
        status.radio,
        status.kill_switch
    )
    .to_ascii_uppercase()
}

fn sanitize(status: &PrivacyStatus) -> PrivacyStatus {
    PrivacyStatus {
        network: allowed(&status.network, &["online", "offline", "unknown"]),
        proxy: allowed(&status.proxy, &["up", "down", "unknown"]),
        tor: allowed(&status.tor, &["up", "down", "unknown"]),
        mesh: allowed(&status.mesh, &["up", "down", "unknown"]),
        radio: allowed(&status.radio, &["up", "down", "unknown"]),
        kill_switch: allowed(&status.kill_switch, &["on", "off", "unknown"]),
    }
}

fn allowed(value: &str, choices: &[&str]) -> String {
    if choices.contains(&value) {
        value.to_owned()
    } else {
        "unknown".to_owned()
    }
}

fn percent(value: Option<u8>) -> String {
    value
        .map(|number| number.min(100).to_string())
        .unwrap_or_else(|| "--".into())
}

pub fn paint_status(canvas: &mut [u8], width: u32, height: u32, text: &str) {
    let width = width as usize;
    let height = height as usize;
    if width == 0 || height == 0 || canvas.len() < width.saturating_mul(height).saturating_mul(4) {
        return;
    }
    let background = [0x18, 0x1c, 0x24, 0xff];
    for pixel in canvas[..width * height * 4].chunks_exact_mut(4) {
        pixel.copy_from_slice(&background);
    }

    let scale = 2_usize;
    let glyph_width = 5 * scale;
    let advance = 6 * scale;
    let text_width = text.chars().count().saturating_mul(advance);
    let mut x = 12_usize.min(width);
    let y = height.saturating_sub(7 * scale) / 2;
    if text_width + 24 < width {
        x = (width - text_width) / 2;
    }
    for character in text.chars() {
        if x + glyph_width > width {
            break;
        }
        let glyph = glyph(character);
        for (row, bits) in glyph.iter().copied().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = x + column * scale + dx;
                        let py = y + row * scale + dy;
                        if px < width && py < height {
                            let offset = (py * width + px) * 4;
                            canvas[offset..offset + 4].copy_from_slice(&[0xe9, 0xed, 0xf2, 0xff]);
                        }
                    }
                }
            }
        }
        x += advance;
    }
}

fn glyph(character: char) -> [u8; 7] {
    match character {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [14, 16, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 1, 14],
        '%' => [17, 2, 4, 8, 16, 17, 0],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatter_exposes_only_coarse_status_and_cpu_memory_values() {
        let text = format_status(
            &PrivacyStatus {
                network: "online".into(),
                proxy: "up".into(),
                tor: "down".into(),
                mesh: "unknown".into(),
                radio: "up".into(),
                kill_switch: "on".into(),
            },
            SystemMetrics {
                cpu_percent: Some(7),
                memory_percent: Some(54),
            },
        );
        assert!(text.contains("CPU 7%"));
        assert!(text.contains("MEM 54%"));
        assert!(text.contains("TOR DOWN"));
        assert!(!text.contains("TITLE"));
        assert!(!text.contains("KEY"));
    }

    #[test]
    fn software_renderer_paints_a_surface_without_out_of_bounds_writes() {
        let mut canvas = vec![0; 320 * 28 * 4];
        paint_status(&mut canvas, 320, 28, "MOSS NET ONLINE");
        assert!(canvas
            .chunks_exact(4)
            .any(|pixel| pixel == [0xe9, 0xed, 0xf2, 0xff]));
        assert!(canvas
            .chunks_exact(4)
            .any(|pixel| pixel == [0x18, 0x1c, 0x24, 0xff]));
        let mut undersized = vec![0; 8];
        paint_status(&mut undersized, 320, 28, "MOSS");
        assert_eq!(undersized, vec![0; 8]);
    }
}
