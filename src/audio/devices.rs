//! Finds microphones and the VB-Cable output, and decides which microphone to use.

use std::fmt;

use anyhow::Result;
use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, DeviceDirection, DeviceId};
use thiserror::Error;

/// Parts of driver names, in lower case.
const VIRTUAL_DRIVERS: [&str; 3] = ["virtual", "voicemeeter", "steam streaming"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u16,
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} Hz, {} ch", self.sample_rate, self.channels)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub direction: Direction,
    /// Or why Windows did not tell it.
    pub format: Result<Format, String>,
    pub is_default: bool,
}

impl DeviceInfo {
    /// Any end of the cable. As a microphone it would make Tysha listen to itself.
    pub fn is_vb_cable(&self) -> bool {
        // The name can be changed in the settings of Windows, the driver cannot.
        let driver = self.driver.to_lowercase();
        (driver.contains("vb-audio") && driver.contains("cable"))
            || self.name.to_lowercase().contains("cable output")
    }

    /// Made by a program, not by hardware. cpal does not tell, so it is a guess by name.
    pub fn is_virtual(&self) -> bool {
        let driver = self.driver.to_lowercase();
        self.is_vb_cable() || VIRTUAL_DRIVERS.iter().any(|part| driver.contains(part))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Picked<'a> {
    pub mic: &'a DeviceInfo,
    /// The virtual default microphone that was skipped.
    pub instead_of: Option<&'a DeviceInfo>,
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum PickError {
    #[error("there is no such microphone")]
    NotFound,
    #[error("several microphones have this in their names:{}", as_lines(.0))]
    Ambiguous(Vec<String>),
    #[error("CABLE Output is where Tysha sends the sound, it cannot be the microphone")]
    IsCable,
    #[error("there is no real microphone")]
    NoRealMicrophone,
    #[error("the default microphone is not a real one, choose one of these with --mic:{}", as_lines(.0))]
    ChooseOne(Vec<String>),
}

fn as_lines(names: &[String]) -> String {
    names.iter().map(|name| format!("\n  {name}")).collect()
}

/// Every sound device that is connected now.
pub fn list() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let defaults: Vec<DeviceId> = [host.default_input_device(), host.default_output_device()]
        .into_iter()
        .flatten()
        .filter_map(|device| device.id().ok())
        .collect();
    // A device that fails here was probably unplugged a moment ago.
    Ok(host
        .devices()?
        .filter_map(|device| describe(&device, &defaults).ok())
        .collect())
}

fn describe(device: &Device, defaults: &[DeviceId]) -> Result<DeviceInfo, cpal::Error> {
    let id = device.id()?;
    let description = device.description()?;
    let (direction, config) = match description.direction() {
        DeviceDirection::Input => (Direction::Input, device.default_input_config()),
        _ => (Direction::Output, device.default_output_config()),
    };
    Ok(DeviceInfo {
        is_default: defaults.contains(&id),
        id: id.to_string(),
        name: description.name().into(),
        driver: description.driver().unwrap_or_default().into(),
        direction,
        format: config
            .map_err(|error| error.to_string())
            .map(|config| Format {
                sample_rate: config.sample_rate(),
                channels: config.channels(),
            }),
    })
}

/// `wanted` is a part of the name. Without it the default microphone is used, but only
/// a real one: a virtual one may carry the sound of Tysha itself.
pub fn pick_microphone<'a>(
    devices: &'a [DeviceInfo],
    wanted: Option<&str>,
) -> Result<Picked<'a>, PickError> {
    let mics: Vec<_> = devices
        .iter()
        .filter(|device| device.direction == Direction::Input)
        .collect();
    if let Some(wanted) = wanted {
        let mic = pick_by_name(&mics, wanted)?;
        return Ok(Picked {
            mic,
            instead_of: None,
        });
    }

    let default = mics.iter().copied().find(|mic| mic.is_default);
    if let Some(mic) = default.filter(|mic| !mic.is_virtual()) {
        return Ok(Picked {
            mic,
            instead_of: None,
        });
    }
    let real: Vec<_> = mics.into_iter().filter(|mic| !mic.is_virtual()).collect();
    match real[..] {
        [] => Err(PickError::NoRealMicrophone),
        [mic] => Ok(Picked {
            mic,
            instead_of: default,
        }),
        _ => Err(PickError::ChooseOne(names(&real))),
    }
}

fn pick_by_name<'a>(mics: &[&'a DeviceInfo], wanted: &str) -> Result<&'a DeviceInfo, PickError> {
    let wanted = wanted.to_lowercase();
    let matching = |is_match: &dyn Fn(&str) -> bool| -> Vec<&'a DeviceInfo> {
        let mics = mics.iter().copied();
        mics.filter(|mic| is_match(&mic.name.to_lowercase()))
            .collect()
    };
    let mut found = matching(&|name| name == wanted);
    if found.is_empty() {
        found = matching(&|name| name.contains(&wanted));
    }

    let nothing_found = found.is_empty();
    found.retain(|mic| !mic.is_vb_cable());
    match found[..] {
        [] if nothing_found => Err(PickError::NotFound),
        [] => Err(PickError::IsCable),
        [mic] => Ok(mic),
        _ => Err(PickError::Ambiguous(names(&found))),
    }
}

fn names(devices: &[&DeviceInfo]) -> Vec<String> {
    devices.iter().map(|device| device.name.clone()).collect()
}

/// VB-Cable has two outputs, and the other one is called "CABLE In 16ch".
pub fn find_cable_input(devices: &[DeviceInfo]) -> Option<&DeviceInfo> {
    devices.iter().find(|device| {
        device.direction == Direction::Output
            && device.is_vb_cable()
            && device.name.to_lowercase().starts_with("cable input")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REALTEK: &str = "Microphone Array (Realtek(R) Audio)";
    const L80: &str = "Microphone (L80PRO)";
    const SONAR: &str = "SteelSeries Sonar - Microphone (SteelSeries Sonar Virtual Audio Device)";
    const STEAM: &str = "Microphone (Steam Streaming Microphone)";
    const CABLE_OUTPUT: &str = "CABLE Output (VB-Audio Virtual Cable)";
    const CABLE_INPUT: &str = "CABLE Input (VB-Audio Virtual Cable)";

    fn device(direction: Direction, name: &str, driver: &str) -> DeviceInfo {
        DeviceInfo {
            id: format!("id of {name}"),
            name: name.into(),
            driver: driver.into(),
            direction,
            format: Err("unknown".into()),
            is_default: false,
        }
    }

    /// Names and drivers as Windows reports them on a real computer.
    fn mic(name: &str) -> DeviceInfo {
        let driver = match name {
            REALTEK => "Realtek(R) Audio",
            L80 => "Intel® Smart Sound Technology for USB Audio",
            SONAR => "SteelSeries Sonar Virtual Audio Device",
            STEAM => "Steam Streaming Microphone",
            CABLE_OUTPUT => "VB-Audio Virtual Cable",
            _ => panic!("unknown microphone {name}"),
        };
        device(Direction::Input, name, driver)
    }

    /// The first microphone is the default one.
    fn mics(names: &[&str]) -> Vec<DeviceInfo> {
        let mut mics: Vec<_> = names.iter().map(|name| mic(name)).collect();
        mics[0].is_default = true;
        mics
    }

    fn picked_name(devices: &[DeviceInfo], wanted: Option<&str>) -> Result<String, PickError> {
        pick_microphone(devices, wanted).map(|picked| picked.mic.name.clone())
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn real_default_microphone_is_used() {
        for names in [[L80, REALTEK, SONAR], [REALTEK, L80, CABLE_OUTPUT]] {
            let devices = mics(&names);
            let picked = pick_microphone(&devices, None).unwrap();

            assert_eq!(picked.mic.name, names[0]);
            assert_eq!(picked.instead_of, None);
        }
    }

    #[test]
    fn virtual_default_with_one_real_microphone_uses_it() {
        for default in [CABLE_OUTPUT, SONAR, STEAM] {
            let devices = mics(&[default, REALTEK]);
            let picked = pick_microphone(&devices, None).unwrap();

            assert_eq!(picked.mic.name, REALTEK);
            assert_eq!(picked.instead_of.unwrap().name, default);
        }
    }

    #[test]
    fn virtual_default_with_several_real_microphones_asks() {
        for default in [CABLE_OUTPUT, SONAR, STEAM] {
            assert_eq!(
                picked_name(&mics(&[default, REALTEK, L80]), None),
                Err(PickError::ChooseOne(strings(&[REALTEK, L80])))
            );
        }
    }

    #[test]
    fn no_default_follows_the_same_rule() {
        let mut one = mics(&[REALTEK, SONAR]);
        one[0].is_default = false;
        let picked = pick_microphone(&one, None).unwrap();
        assert_eq!((picked.mic, picked.instead_of), (&one[0], None));

        let mut two = mics(&[REALTEK, L80]);
        two[0].is_default = false;
        let expected = PickError::ChooseOne(strings(&[REALTEK, L80]));
        assert_eq!(picked_name(&two, None), Err(expected));
    }

    #[test]
    fn only_virtual_microphones_is_an_error() {
        for devices in [mics(&[CABLE_OUTPUT, SONAR]), Vec::new()] {
            assert_eq!(
                picked_name(&devices, None),
                Err(PickError::NoRealMicrophone)
            );
        }
    }

    #[test]
    fn cable_output_is_never_a_microphone() {
        // It can be renamed in the settings of Windows, but the driver keeps its name.
        let mut renamed = mic(CABLE_OUTPUT);
        renamed.name = "Мій мікрофон".into();
        renamed.is_default = true;
        let devices = [renamed, mic(CABLE_OUTPUT), mic(REALTEK)];

        for wanted in [CABLE_OUTPUT, "cable", "мій МІКРОФОН"] {
            assert_eq!(
                picked_name(&devices, Some(wanted)),
                Err(PickError::IsCable),
                "{wanted}"
            );
        }
        assert_eq!(picked_name(&devices, None).unwrap(), REALTEK);
    }

    #[test]
    fn microphone_is_found_by_a_part_of_its_name() {
        let devices = mics(&[REALTEK, L80, SONAR, STEAM, CABLE_OUTPUT]);

        assert_eq!(picked_name(&devices, Some("l80")).unwrap(), L80);
        assert_eq!(picked_name(&devices, Some("realtek")).unwrap(), REALTEK);
        // A virtual microphone is fine if it was asked for.
        assert_eq!(picked_name(&devices, Some("sonar")).unwrap(), SONAR);
        assert_eq!(
            picked_name(&devices, Some("nothing")),
            Err(PickError::NotFound)
        );
    }

    #[test]
    fn ambiguous_name_is_an_error() {
        let devices = mics(&[REALTEK, L80, STEAM, CABLE_OUTPUT]);

        assert_eq!(
            picked_name(&devices, Some("microphone")),
            Err(PickError::Ambiguous(strings(&[REALTEK, L80, STEAM])))
        );
    }

    #[test]
    fn full_name_wins_over_a_part() {
        let mut devices = mics(&[REALTEK, L80]);
        devices[0].name = "Microphone (L80PRO) 2".into();

        assert_eq!(picked_name(&devices, Some(L80)).unwrap(), L80);
    }

    #[test]
    fn outputs_are_never_microphones() {
        let speakers = device(Direction::Output, "Speakers (L80PRO)", "USB Audio");
        let mut default_speakers = speakers.clone();
        default_speakers.is_default = true;

        assert_eq!(
            picked_name(&[speakers], Some("l80")),
            Err(PickError::NotFound)
        );
        assert_eq!(
            picked_name(&[default_speakers], None),
            Err(PickError::NoRealMicrophone)
        );
    }

    #[test]
    fn finds_cable_input_not_16ch() {
        let output = |name| device(Direction::Output, name, "VB-Audio Virtual Cable");
        let devices = [
            mic(CABLE_OUTPUT),
            device(Direction::Output, "Speakers (L80PRO)", "USB Audio"),
            output("CABLE In 16ch (VB-Audio Virtual Cable)"),
            output(CABLE_INPUT),
        ];

        assert_eq!(find_cable_input(&devices).unwrap().name, CABLE_INPUT);
        assert_eq!(find_cable_input(&devices[..3]), None);
    }

    #[test]
    fn marks_virtual_devices() {
        let input = |name, driver| device(Direction::Input, name, driver);

        assert!(mic(SONAR).is_virtual());
        assert!(mic(STEAM).is_virtual());
        assert!(mic(CABLE_OUTPUT).is_virtual());
        assert!(input("VoiceWave Microphone", "EaseUS Virtual Device").is_virtual());
        assert!(input("Voicemeeter Out B1", "VB-Audio Voicemeeter VAIO").is_virtual());

        assert!(!mic(REALTEK).is_virtual());
        assert!(!mic(L80).is_virtual());
        assert!(!input("Headset", "HOCO EQ6 Hands-Free").is_virtual());
    }
}
