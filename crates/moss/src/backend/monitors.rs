//! Which monitors are connected to a graphics card, and how each is to be driven.

use crate::config::{OutputConfig, WantedMode};
use smithay::{
    output::{Mode as OutputMode, Subpixel},
    reexports::drm::control::{
        connector::{self, SubPixel},
        crtc, Device, Mode, ModeFlags, ModeTypeFlags,
    },
};
use std::io;

/// A monitor that is connected and has something to show a picture with.
#[derive(Debug, Clone)]
pub struct Monitor {
    pub connector: connector::Handle,
    /// The kind of connector and its number, such as `DP-1`.
    pub name: String,
    pub make: String,
    pub model: String,
    pub millimetres: (i32, i32),
    pub subpixel: Subpixel,
    pub modes: Vec<Mode>,
    /// The parts of the card that can drive it, the one that already does first.
    pub crtcs: Vec<crtc::Handle>,
}

/// Looks at every connector of the card.
pub fn connected(card: &impl Device) -> io::Result<Vec<Monitor>> {
    let resources = card.resource_handles()?;
    let mut monitors = Vec::new();
    for handle in resources.connectors() {
        // One that went away in this moment, as those of a docking station do, is no error.
        let Ok(connector) = card.get_connector(*handle, true) else {
            continue;
        };
        if connector.state() != connector::State::Connected || connector.modes().is_empty() {
            continue;
        }
        let properties = Properties::of(card, *handle);
        if properties.not_a_desktop {
            continue;
        }
        let encoders = connector.encoders().iter();
        let encoders = encoders.filter_map(|encoder| card.get_encoder(*encoder).ok());
        let mut crtcs: Vec<crtc::Handle> = Vec::new();
        for encoder in encoders {
            for crtc in resources.filter_crtcs(encoder.possible_crtcs()) {
                if !crtcs.contains(&crtc) {
                    crtcs.push(crtc);
                }
            }
        }
        let current = connector.current_encoder();
        let current = current.and_then(|encoder| card.get_encoder(encoder).ok()?.crtc());
        crtcs.sort_by_key(|crtc| Some(*crtc) != current);
        let (make, model) = identity(&properties.edid);
        let (width, height) = connector.size().unwrap_or_default();
        monitors.push(Monitor {
            connector: *handle,
            name: format!(
                "{}-{}",
                connector.interface().as_str(),
                connector.interface_id()
            ),
            make,
            model,
            millimetres: (width as i32, height as i32),
            subpixel: match connector.subpixel() {
                SubPixel::HorizontalRgb => Subpixel::HorizontalRgb,
                SubPixel::HorizontalBgr => Subpixel::HorizontalBgr,
                SubPixel::VerticalRgb => Subpixel::VerticalRgb,
                SubPixel::VerticalBgr => Subpixel::VerticalBgr,
                SubPixel::None => Subpixel::None,
                _ => Subpixel::Unknown,
            },
            modes: connector.modes().to_vec(),
            crtcs,
        });
    }
    Ok(monitors)
}

#[derive(Default)]
struct Properties {
    edid: Vec<u8>,
    /// Headsets for virtual reality say that they are not for windows.
    not_a_desktop: bool,
}

impl Properties {
    fn of(card: &impl Device, connector: connector::Handle) -> Self {
        let mut found = Self::default();
        let Ok(values) = card.get_properties(connector) else {
            return found;
        };
        for (handle, raw) in values.iter() {
            let Ok(info) = card.get_property(*handle) else {
                continue;
            };
            match info.name().to_bytes() {
                // Without a description, the property is there but empty.
                b"EDID" => found.edid = card.get_property_blob(*raw).unwrap_or_default(),
                b"non-desktop" => found.not_a_desktop = *raw != 0,
                _ => {}
            }
        }
        found
    }
}

/// The maker's three letters and the name of the model, from the description that a monitor
/// gives of itself.
fn identity(edid: &[u8]) -> (String, String) {
    let unknown = || "Unknown".to_owned();
    if edid.len() < 128 || edid[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return (unknown(), unknown());
    }
    let packed = u16::from_be_bytes([edid[8], edid[9]]);
    let letter = |shift: u16| {
        let number = (packed >> shift & 0x1f) as u8;
        (1..=26).contains(&number).then(|| (b'@' + number) as char)
    };
    let make: Option<String> = [10, 5, 0].into_iter().map(letter).collect();
    // Four descriptions of 18 bytes follow. The one of kind 0xfc holds the name.
    let name = edid[54..126]
        .as_chunks::<18>()
        .0
        .iter()
        .find(|part| part[..4] == [0, 0, 0, 0xfc])
        .map(|part| {
            let text = part[5..].split(|byte| *byte == b'\n').next();
            let text = String::from_utf8_lossy(text.unwrap_or_default());
            text.chars().filter(|c| !c.is_control()).collect::<String>()
        })
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    let product = u16::from_le_bytes([edid[10], edid[11]]);
    (
        make.unwrap_or_else(unknown),
        name.unwrap_or_else(|| format!("0x{product:04X}")),
    )
}

/// The mode that the settings ask for, or else the one that the monitor prefers.
pub fn choose_mode(monitor: &Monitor, settings: &OutputConfig) -> Mode {
    let offers: Vec<Offer> = monitor.modes.iter().map(Offer::from).collect();
    let wanted = settings.wanted_mode().unwrap_or_default();
    let chosen = wanted.and_then(|wanted| fitting(&offers, wanted));
    if wanted.is_some() && chosen.is_none() {
        eprintln!(
            "moss: {} has no mode {}; using the one it prefers",
            monitor.name, settings.mode
        );
    }
    monitor.modes[chosen.unwrap_or_else(|| preferred(&offers))]
}

/// What matters of a mode when one is chosen.
#[derive(Debug, Clone, Copy)]
struct Offer {
    size: (u16, u16),
    /// In thousandths of a hertz.
    refresh: i32,
    preferred: bool,
    interlaced: bool,
}

impl From<&Mode> for Offer {
    fn from(mode: &Mode) -> Self {
        Self {
            size: mode.size(),
            refresh: OutputMode::from(*mode).refresh,
            preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
            interlaced: mode.flags().contains(ModeFlags::INTERLACE),
        }
    }
}

/// The offer of the right size that comes closest to the wanted rate, or the fastest one.
fn fitting(offers: &[Offer], wanted: WantedMode) -> Option<usize> {
    let fits = offers
        .iter()
        .enumerate()
        .filter(|(_, offer)| offer.size == (wanted.width, wanted.height));
    let best = fits.min_by_key(|(_, offer)| {
        let distance = match wanted.hertz {
            Some(hertz) => (i64::from(offer.refresh) - (hertz * 1000.0) as i64).abs(),
            None => -i64::from(offer.refresh),
        };
        (offer.interlaced, distance)
    });
    best.map(|(index, _)| index)
}

/// The mode that the monitor prefers, or else the largest and fastest. There is at least one.
fn preferred(offers: &[Offer]) -> usize {
    let rank = |offer: &Offer| {
        let (width, height) = offer.size;
        let area = u32::from(width) * u32::from(height);
        (offer.preferred, !offer.interlaced, area, offer.refresh)
    };
    let mut best = 0;
    for (index, offer) in offers.iter().enumerate() {
        if rank(offer) > rank(&offers[best]) {
            best = index;
        }
    }
    best
}

/// Gives each monitor one of the parts that can drive it, none of them twice. Serves as many
/// monitors as possible, and the first ones if it cannot serve them all.
pub fn distribute<T: Copy + PartialEq>(choices: &[Vec<T>], taken: &[T]) -> Vec<Option<T>> {
    let mut given: Vec<Option<T>> = vec![None; choices.len()];
    for index in 0..choices.len() {
        let mut tried = taken.to_vec();
        give(index, choices, &mut given, &mut tried);
    }
    given
}

/// Finds a part for one monitor. Another one may have to move on to a different part for it.
fn give<T: Copy + PartialEq>(
    index: usize,
    choices: &[Vec<T>],
    given: &mut [Option<T>],
    tried: &mut Vec<T>,
) -> bool {
    for choice in &choices[index] {
        if tried.contains(choice) {
            continue;
        }
        tried.push(*choice);
        let holder = given.iter().position(|given| *given == Some(*choice));
        if holder.is_none_or(|holder| give(holder, choices, given, tried)) {
            given[index] = Some(*choice);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(width: u16, height: u16, refresh: i32) -> Offer {
        Offer {
            size: (width, height),
            refresh,
            preferred: false,
            interlaced: false,
        }
    }

    fn wanted(mode: &str) -> WantedMode {
        let settings = OutputConfig {
            mode: mode.into(),
            ..OutputConfig::default()
        };
        settings.wanted_mode().unwrap().unwrap()
    }

    #[test]
    fn a_mode_is_chosen_by_size_and_rate() {
        let offers = [
            offer(1920, 1080, 59_940),
            Offer {
                interlaced: true,
                ..offer(1920, 1080, 120_000)
            },
            offer(1920, 1080, 144_001),
            offer(2560, 1440, 60_000),
        ];
        assert_eq!(fitting(&offers, wanted("1920x1080")), Some(2));
        assert_eq!(fitting(&offers, wanted("1920x1080@60")), Some(0));
        assert_eq!(fitting(&offers, wanted("1920x1080@144")), Some(2));
        assert_eq!(fitting(&offers, wanted("2560x1440@165")), Some(3));
        assert_eq!(fitting(&offers, wanted("800x600")), None);
    }

    #[test]
    fn without_a_wish_the_monitor_decides() {
        let mut offers = [
            offer(3840, 2160, 30_000),
            offer(1920, 1080, 60_000),
            offer(3840, 2160, 60_000),
        ];
        assert_eq!(preferred(&offers), 2);
        offers[1].preferred = true;
        assert_eq!(preferred(&offers), 1);
    }

    #[test]
    fn as_many_monitors_as_possible_are_driven() {
        // The first would take the only part that the second can use.
        assert_eq!(distribute(&[vec![1, 2], vec![1]], &[]), [Some(2), Some(1)]);
        // Parts in use stay with their monitors.
        assert_eq!(distribute(&[vec![1, 2], vec![1]], &[1]), [Some(2), None]);
        // With too few of them, the first monitors win.
        assert_eq!(
            distribute(&[vec![1, 2], vec![1, 2], vec![1, 2]], &[]),
            [Some(2), Some(1), None]
        );
        assert_eq!(distribute::<u8>(&[vec![]], &[]), [None]);
    }

    #[test]
    fn a_monitor_says_who_made_it() {
        let mut edid = vec![0; 128];
        edid[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        // D, E, L, as five bits each.
        edid[8..10].copy_from_slice(&(4u16 << 10 | 5 << 5 | 12).to_be_bytes());
        edid[10..12].copy_from_slice(&0x41D9u16.to_le_bytes());
        assert_eq!(identity(&edid), ("DEL".into(), "0x41D9".into()));
        edid[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
        edid[77..90].copy_from_slice(b"DELL U2720Q\n ");
        assert_eq!(identity(&edid), ("DEL".into(), "DELL U2720Q".into()));
    }

    #[test]
    fn a_broken_description_does_no_harm() {
        let nobody = ("Unknown".to_owned(), "Unknown".to_owned());
        for length in [0, 1, 8, 127, 128, 256] {
            assert_eq!(identity(&vec![0; length]), nobody);
        }
        let mut edid = vec![0xff; 128];
        edid[0] = 0;
        edid[7] = 0;
        // Letters beyond Z make no name.
        assert_eq!(identity(&edid).0, "Unknown");
    }
}
