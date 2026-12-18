// SPDX-License-Identifier: GPL-3.0-only

//! What the root helper does and checks, shared by the helper and the page that starts it.
//!
//! ```text
//! wmde-print-helper add NAME URI MODEL       lpadmin -p NAME -E -v URI -m MODEL
//! wmde-print-helper delete NAME              lpadmin -x NAME
//! wmde-print-helper default NAME             lpadmin -d NAME
//! wmde-print-helper pause NAME               cupsdisable NAME
//! wmde-print-helper resume NAME              cupsenable NAME, cupsaccept NAME
//! wmde-print-helper configure NAME KEY=VALUE...
//!                                            lpadmin -p NAME with -D, -L and -o KEY-default
//! wmde-print-helper cancel-all NAME          cancel -a NAME
//! wmde-print-helper cancel JOB               cancel JOB
//! wmde-print-helper devices                  lpinfo -l -v, one device a line
//! ```

/// The root helper, started through pkexec.
pub const HELPER_PATH: &str = "/usr/lib/wmde/wmde-print-helper";

/// The helper's exit codes.
pub mod exit {
    /// A CUPS tool failed; its error is on stderr.
    pub const FAILED: u8 = 1;
    /// Wrong arguments.
    pub const USAGE: u8 = 2;
}

/// The keys `configure` takes: the description, the location, and the defaults whose
/// `*-default` attribute the options dialog edits.
pub const CONFIGURE_KEYS: [&str; 6] = [
    "info",
    "location",
    "media",
    "sides",
    "print-color-mode",
    "print-quality",
];

/// A queue name CUPS takes: printable, without space, `/`, `\`, `'`, `"`, `?`, `#`, up to 127
/// bytes, and not starting with `-`, which the tools would read as an option.
pub fn valid_printer_name(name: &str) -> bool {
    (1..=127).contains(&name.len())
        && !name.starts_with('-')
        && name.chars().all(|c| {
            !c.is_control()
                && !c.is_whitespace()
                && !matches!(c, '/' | '\\' | '\'' | '"' | '?' | '#')
        })
}

/// A device URI: a scheme, `:`, then printable text without spaces.
pub fn valid_uri(uri: &str) -> bool {
    let Some((scheme, rest)) = uri.split_once(':') else {
        return false;
    };
    uri.len() <= 1024
        && !rest.is_empty()
        && scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase())
        && scheme
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
        && rest.chars().all(|c| c.is_ascii_graphic())
}

/// A driver: `everywhere` or a PPD name from CUPS's list.
pub fn valid_model(model: &str) -> bool {
    (1..=512).contains(&model.len())
        && !model.starts_with('-')
        && model.chars().all(|c| !c.is_control() && !c.is_whitespace())
}

/// The description or the location of a printer.
pub fn valid_text(text: &str) -> bool {
    text.len() <= 256 && !text.chars().any(char::is_control)
}

/// A default's value: a keyword, or a number for `print-quality`.
pub fn valid_keyword(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// One `configure` argument, checked: `(key, value)`.
pub fn configure_pair(argument: &str) -> Option<(&str, &str)> {
    let (key, value) = argument.split_once('=')?;
    if !CONFIGURE_KEYS.contains(&key) {
        return None;
    }
    let valid = match key {
        "info" | "location" => valid_text(value),
        _ => valid_keyword(value),
    };
    valid.then_some((key, value))
}

/// A device CUPS's backends report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub uri: String,
    /// `network`, `direct`, `serial`, `file`.
    pub class: String,
    pub info: String,
    pub make_and_model: String,
    pub device_id: String,
    pub location: String,
}

impl Device {
    /// What the list shows.
    pub fn title(&self) -> &str {
        if !self.info.is_empty() {
            &self.info
        } else if !self.make_and_model.is_empty() && self.make_and_model != "Unknown" {
            &self.make_and_model
        } else {
            &self.uri
        }
    }

    /// The printer speaks IPP itself and needs no driver: `lpadmin -m everywhere` reads what
    /// it needs from the printer.
    pub fn driverless(&self) -> bool {
        let uri = self.uri.to_ascii_lowercase();
        uri.starts_with("ipp://")
            || uri.starts_with("ipps://")
            || (uri.starts_with("dnssd://")
                && (uri.contains("._ipp._tcp") || uri.contains("._ipps._tcp")))
    }

    /// How the computer reaches the device, to tell apart the entries one printer gets for
    /// each way it offers: `IPP`, `IPPS`, `LPD`, `AppSocket`, `USB`, else the scheme. A device
    /// found without mDNS adds its host.
    pub fn protocol(&self) -> String {
        let scheme = self.uri.split(':').next().unwrap_or_default();
        let rest = self.uri.split_once("://").map_or("", |(_, rest)| rest);
        if scheme == "dnssd" {
            let service = [
                ("._ipps._tcp", "IPPS"),
                ("._ipp._tcp", "IPP"),
                ("._printer._tcp", "LPD"),
                ("._pdl-datastream._tcp", "AppSocket"),
            ]
            .iter()
            .find(|(service, _)| rest.contains(service))
            .map_or("mDNS", |(_, name)| name);
            return service.to_owned();
        }

        let name = match scheme {
            "ipp" | "http" => "IPP".to_owned(),
            "ipps" | "https" => "IPPS".to_owned(),
            "lpd" => "LPD".to_owned(),
            "socket" => "AppSocket".to_owned(),
            other => other.to_ascii_uppercase(),
        };
        let host = self.host();
        // A name ending in .local came over mDNS and says nothing more.
        if host.is_empty() || host.ends_with(".local") || scheme == "usb" {
            name
        } else {
            format!("{name} {host}")
        }
    }

    /// The host of the device's address, without the port.
    pub fn host(&self) -> &str {
        let rest = self.uri.split_once("://").map_or("", |(_, rest)| rest);
        let host = rest.split(['/', '?']).next().unwrap_or_default();
        host.rsplit_once(':')
            .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
            .map_or(host, |(host, _)| host)
    }

    /// A queue name for the device: its model, else its name, else the host of its address.
    pub fn queue_name(&self) -> String {
        let model = self.make_and_model.trim();
        if !model.is_empty() && model != "Unknown" {
            suggested_name(model)
        } else if !self.info.trim().is_empty() {
            suggested_name(&self.info)
        } else {
            suggested_name(self.host())
        }
    }

    /// The device as one line of the helper's output: tab-separated fields.
    pub fn to_line(&self) -> String {
        [
            &self.uri,
            &self.class,
            &self.info,
            &self.make_and_model,
            &self.device_id,
            &self.location,
        ]
        .iter()
        .map(|field| field.replace(['\t', '\n', '\r'], " "))
        .collect::<Vec<_>>()
        .join("\t")
    }

    pub fn from_line(line: &str) -> Option<Self> {
        let mut fields = line.split('\t').map(str::to_owned);
        let uri = fields.next().filter(|uri| !uri.is_empty())?;
        Some(Self {
            uri,
            class: fields.next().unwrap_or_default(),
            info: fields.next().unwrap_or_default(),
            make_and_model: fields.next().unwrap_or_default(),
            device_id: fields.next().unwrap_or_default(),
            location: fields.next().unwrap_or_default(),
        })
    }
}

/// Reads `lpinfo -l -v` in the C locale. Bare backend names, which only say a scheme exists,
/// are left out: they are no device.
pub fn parse_devices(output: &str) -> Vec<Device> {
    let mut devices: Vec<Device> = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if let Some(uri) = line.strip_prefix("Device: uri = ") {
            devices.push(Device {
                uri: uri.to_owned(),
                ..Device::default()
            });
            continue;
        }
        let (Some(device), Some((key, value))) = (devices.last_mut(), line.split_once(" = "))
        else {
            continue;
        };
        let value = value.to_owned();
        match key {
            "class" => device.class = value,
            "info" => device.info = value,
            "make-and-model" => device.make_and_model = value,
            "device-id" => device.device_id = value,
            "location" => device.location = value,
            _ => {}
        }
    }
    devices.retain(|device| device.uri.contains(":/"));
    devices
}

/// A queue name for a new printer from what it calls itself.
pub fn suggested_name(title: &str) -> String {
    let mut name = String::new();
    for c in title.trim().chars() {
        let c = if c.is_whitespace() || !valid_printer_name(&c.to_string()) {
            '_'
        } else {
            c
        };
        if !(c == '_' && name.ends_with('_')) && name.len() + c.len_utf8() <= 127 {
            name.push(c);
        }
    }
    let name = name.trim_matches(|c| c == '_' || c == '-').to_owned();
    if name.is_empty() {
        "Printer".to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_tools_would_misread_are_refused() {
        assert!(valid_printer_name("EPSON_L6260_Series"));
        assert!(valid_printer_name("Офіс-2"));
        for bad in [
            "", "-x", "a b", "a/b", "a#b", "a?b", "a'b", "a\"b", "a\\b", "a\tb",
        ] {
            assert!(!valid_printer_name(bad), "{bad:?}");
        }
        assert!(!valid_printer_name(&"a".repeat(128)));
    }

    #[test]
    fn uris_models_and_values() {
        assert!(valid_uri("ipp://192.168.1.5/ipp/print"));
        assert!(valid_uri(
            "dnssd://EPSON%20L6260%20Series._ipp._tcp.local/?uuid=1"
        ));
        assert!(valid_uri("usb://HP/LaserJet?serial=X"));
        assert!(valid_uri("socket://10.0.0.2:9100"));
        for bad in ["", "-v", "ipp", "IPP://x", "ipp://a b", "ipp:", "1ipp://x"] {
            assert!(!valid_uri(bad), "{bad:?}");
        }

        assert!(valid_model("everywhere"));
        assert!(valid_model("gutenprint.5.3://bjc-PIXMA-iP4000/expert"));
        assert!(!valid_model("-x"));
        assert!(!valid_model("a b"));

        assert_eq!(
            configure_pair("media=iso_a4_210x297mm"),
            Some(("media", "iso_a4_210x297mm"))
        );
        assert_eq!(
            configure_pair("print-quality=5"),
            Some(("print-quality", "5"))
        );
        assert_eq!(
            configure_pair("location=Кімната 2"),
            Some(("location", "Кімната 2"))
        );
        assert_eq!(configure_pair("info="), Some(("info", "")));
        assert_eq!(configure_pair("media=a 4"), None);
        assert_eq!(configure_pair("job-sheets=none"), None);
        assert_eq!(configure_pair("location=a\nb"), None);
    }

    #[test]
    fn lpinfo_reads_into_devices_without_bare_backends() {
        let output = "\
Device: uri = socket
        class = network
        info = AppSocket/HP JetDirect
        make-and-model = Unknown
        device-id =
        location =
Device: uri = dnssd://EPSON%20L6260%20Series._ipp._tcp.local/?uuid=cfe92100
        class = network
        info = EPSON L6260 Series
        make-and-model = EPSON L6260 Series
        device-id = MFG:EPSON;MDL:L6260 Series;
        location =
Device: uri = usb://HP/LaserJet%201020?serial=FN0
        class = direct
        info = HP LaserJet 1020
        make-and-model = HP LaserJet 1020
        device-id = MFG:Hewlett-Packard;MDL:HP LaserJet 1020;
        location =
";
        let devices = parse_devices(output);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].info, "EPSON L6260 Series");
        assert!(devices[0].driverless());
        assert_eq!(devices[1].class, "direct");
        assert!(!devices[1].driverless());

        assert_eq!(devices[0].protocol(), "IPP");
        assert_eq!(devices[1].protocol(), "USB");

        let line = devices[1].to_line();
        assert_eq!(Device::from_line(&line), Some(devices[1].clone()));
    }

    #[test]
    fn each_way_to_one_printer_reads_apart() {
        let protocol = |uri: &str| {
            Device {
                uri: uri.to_owned(),
                ..Device::default()
            }
            .protocol()
        };
        assert_eq!(protocol("dnssd://EPSON._printer._tcp.local/"), "LPD");
        assert_eq!(protocol("dnssd://EPSON._ipps._tcp.local/?uuid=1"), "IPPS");
        assert_eq!(protocol("ipps://EPSON%20L6260._ipps._tcp.local/"), "IPPS");
        assert_eq!(
            protocol("lpd://172.17.6.74:515/PASSTHRU"),
            "LPD 172.17.6.74"
        );
        assert_eq!(protocol("socket://10.0.0.2:9100"), "AppSocket 10.0.0.2");
        assert_eq!(protocol("cups-pdf:/"), "CUPS-PDF");
    }

    #[test]
    fn a_queue_is_named_after_the_model_or_the_host() {
        let found = Device {
            uri: "ipps://WMDE%20Test._ipps._tcp.local/".into(),
            info: "WMDE Test Printer (driverless)".into(),
            make_and_model: "WMDE Test Printer".into(),
            ..Device::default()
        };
        assert_eq!(found.queue_name(), "WMDE_Test_Printer");

        let typed = Device {
            uri: "ipp://192.168.1.20:631/ipp/print".into(),
            ..Device::default()
        };
        assert_eq!(typed.queue_name(), "192.168.1.20");
    }

    #[test]
    fn a_new_printer_gets_a_name_cups_takes() {
        assert_eq!(suggested_name("EPSON L6260 Series"), "EPSON_L6260_Series");
        assert_eq!(suggested_name("HP #1 / office"), "HP_1_office");
        assert_eq!(suggested_name("  "), "Printer");
        assert!(valid_printer_name(&suggested_name("-- a b --")));
    }
}
