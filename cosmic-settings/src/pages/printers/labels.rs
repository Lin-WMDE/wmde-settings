// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: what the printers page calls CUPS's states, reasons and option values.

use wmde_printing::cups::{Job, Printer};

/// The line under a printer's name: default, state, queue.
pub fn status(printer: &Printer) -> String {
    let mut parts: Vec<String> = Vec::new();
    if printer.is_default {
        parts.push(fl!("printers", "default"));
    }

    let reason = printer
        .reasons
        .iter()
        .find_map(|reason| self::reason(reason));
    parts.push(if printer.stopped() {
        fl!("printers", "stopped")
    } else if let Some(reason) = reason.clone() {
        reason
    } else if printer.state == 4 {
        fl!("printers", "printing")
    } else {
        fl!("printers", "idle")
    });
    if printer.stopped()
        && let Some(reason) = reason
    {
        parts.push(reason);
    }
    if !printer.accepting {
        parts.push(fl!("printers", "rejecting"));
    }
    if printer.queued > 0 {
        parts.push(fl!("printers", "queued", count = printer.queued));
    }
    parts.join(", ")
}

/// A `printer-state-reasons` keyword the user can act on, without its severity suffix.
fn reason(keyword: &str) -> Option<String> {
    let keyword = ["-error", "-warning", "-report"]
        .iter()
        .find_map(|suffix| keyword.strip_suffix(suffix))
        .unwrap_or(keyword);
    Some(match keyword {
        "media-empty" | "media-needed" => fl!("printers-reason", "media-empty"),
        "media-jam" => fl!("printers-reason", "media-jam"),
        "media-low" => fl!("printers-reason", "media-low"),
        "marker-supply-low" | "toner-low" => fl!("printers-reason", "supply-low"),
        "marker-supply-empty" | "toner-empty" => fl!("printers-reason", "supply-empty"),
        "cover-open" | "door-open" | "interlock-open" => fl!("printers-reason", "open"),
        "offline" => fl!("printers-reason", "offline"),
        "connecting-to-device" => fl!("printers-reason", "connecting"),
        _ => return None,
    })
}

pub fn job_state(job: &Job) -> String {
    match job.state {
        4 => fl!("printers-jobs", "held"),
        5 => fl!("printers-jobs", "processing"),
        6 => fl!("printers-jobs", "stopped"),
        _ => fl!("printers-jobs", "pending"),
    }
}

/// A `media` keyword: the common sizes by their names, others as CUPS names them.
pub fn media(keyword: &str) -> String {
    // A CUPS suffix such as `.Borderless` starts with a capital; the sizes carry dots of their own.
    let base = keyword
        .rsplit_once('.')
        .filter(|(_, suffix)| suffix.starts_with(|c: char| c.is_ascii_uppercase()))
        .map_or(keyword, |(base, _)| base);
    let name = match base {
        "iso_a3_297x420mm" => "A3",
        "iso_a4_210x297mm" => "A4",
        "iso_a5_148x210mm" => "A5",
        "iso_a6_105x148mm" => "A6",
        "iso_b5_176x250mm" => "B5",
        "jis_b5_182x257mm" => "B5 (JIS)",
        "iso_dl_110x220mm" => "DL",
        "iso_c5_162x229mm" => "C5",
        "na_letter_8.5x11in" => "Letter",
        "na_legal_8.5x14in" => "Legal",
        "na_executive_7.25x10.5in" => "Executive",
        "na_index-4x6_4x6in" => return fl!("printers-media", "photo-10x15"),
        "na_5x7_5x7in" => return fl!("printers-media", "photo-13x18"),
        _ => {
            // class_name_size: the name and the size say most.
            let mut parts = base.splitn(3, '_');
            return match (parts.next(), parts.next(), parts.next()) {
                (Some(_), Some(name), Some(size)) => format!("{name} ({size})"),
                _ => keyword.to_owned(),
            };
        }
    };
    name.to_owned()
}

pub fn sides(keyword: &str) -> String {
    match keyword {
        "one-sided" => fl!("printers-sides", "one-sided"),
        "two-sided-long-edge" => fl!("printers-sides", "long-edge"),
        "two-sided-short-edge" => fl!("printers-sides", "short-edge"),
        other => other.to_owned(),
    }
}

pub fn color(keyword: &str) -> String {
    match keyword {
        "color" => fl!("printers-color", "color"),
        "monochrome" => fl!("printers-color", "monochrome"),
        "auto" => fl!("printers-color", "auto"),
        other => other.to_owned(),
    }
}

/// `print-quality` comes as its enum number.
pub fn quality(value: &str) -> String {
    match value {
        "3" => fl!("printers-quality", "draft"),
        "4" => fl!("printers-quality", "normal"),
        "5" => fl!("printers-quality", "high"),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_names() {
        assert_eq!(media("iso_a4_210x297mm"), "A4");
        assert_eq!(media("iso_a4_210x297mm.Borderless"), "A4");
        assert_eq!(media("na_letter_8.5x11in"), "Letter");
        assert_eq!(media("na_number-10_4.125x9.5in"), "number-10 (4.125x9.5in)");
        assert_eq!(media("om_photo-l_89x127mm"), "photo-l (89x127mm)");
        assert_eq!(media("custom"), "custom");
    }
}
