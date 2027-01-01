//! Keyboards, mice, touchpads, and touch screens, set up as the configuration says.

use crate::config::Input;
use smithay::{
    input::keyboard::LedState,
    reexports::input::{Device, DeviceCapability},
};

/// The devices that are plugged in.
#[derive(Default)]
pub struct Devices {
    devices: Vec<Device>,
    lights: LedState,
}

impl Devices {
    pub fn add(&mut self, mut device: Device, settings: &Input) {
        set_up(&mut device, settings);
        if device.has_capability(DeviceCapability::Keyboard) {
            device.led_update(self.lights.into());
        }
        self.devices.push(device);
    }

    pub fn remove(&mut self, device: &Device) {
        self.devices.retain(|known| known != device);
    }

    pub fn set_up_again(&mut self, settings: &Input) {
        for device in &mut self.devices {
            set_up(device, settings);
        }
    }

    /// Lights up Caps Lock and the like on every keyboard.
    pub fn show_lights(&mut self, lights: LedState) {
        if self.lights != lights {
            self.lights = lights;
            self.show_lights_again();
        }
    }

    /// For when another session had the devices in between.
    pub fn show_lights_again(&mut self) {
        for device in &mut self.devices {
            if device.has_capability(DeviceCapability::Keyboard) {
                device.led_update(self.lights.into());
            }
        }
    }
}

fn set_up(device: &mut Device, settings: &Input) {
    let mut results = Vec::new();
    if device.config_tap_finger_count() > 0 {
        results.push(device.config_tap_set_enabled(settings.tap_to_click));
    }
    if device.config_dwt_is_available() {
        results.push(device.config_dwt_set_enabled(settings.disable_while_typing));
    }
    if device.config_scroll_has_natural_scroll() {
        let natural = settings.natural_scroll;
        results.push(device.config_scroll_set_natural_scroll_enabled(natural));
    }
    if device.config_left_handed_is_available() {
        results.push(device.config_left_handed_set(settings.left_handed));
    }
    if device.config_accel_is_available() {
        results.push(device.config_accel_set_speed(settings.pointer_speed));
    }
    for error in results.into_iter().filter_map(Result::err) {
        eprintln!("moss: could not set up {}: {error:?}", device.name());
    }
}
