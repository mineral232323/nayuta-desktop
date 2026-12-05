//! Stable COM / TSF GUIDs for the Nayuta Windows Text Service.
//!
//! These GUIDs identify the COM class, Japanese input profile, and TSF display attributes in the
//! Windows registry. Never change them after shipping a release.

/// Raw 128-bit GUID components (`data1`, `data2`, `data3`, `data4`), usable on every OS for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl RawGuid {
    /// Formats the GUID in canonical Windows registry brace notation: `{XXXXXXXX-XXXX-...}`.
    pub fn to_registry_string(self) -> String {
        format!(
            "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            self.data1,
            self.data2,
            self.data3,
            self.data4[0],
            self.data4[1],
            self.data4[2],
            self.data4[3],
            self.data4[4],
            self.data4[5],
            self.data4[6],
            self.data4[7],
        )
    }

    #[cfg(windows)]
    pub const fn to_windows(self) -> windows_core::GUID {
        windows_core::GUID::from_values(self.data1, self.data2, self.data3, self.data4)
    }
}

/// COM CLSID for `NayutaTextService`: `{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}`.
pub const CLSID_NAYUTA_TEXT_SERVICE: RawGuid = RawGuid {
    data1: 0x8C4D_3B2A,
    data2: 0x6E1F,
    data3: 0x4A95,
    data4: [0x9B, 0x3C, 0x7D, 0x2E, 0x5F, 0x1A, 0x4B, 0x01],
};

/// TSF Japanese (`ja-JP`, `0x0411`) input processor profile GUID:
/// `{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B02}`.
pub const GUID_NAYUTA_PROFILE: RawGuid = RawGuid {
    data1: 0x8C4D_3B2A,
    data2: 0x6E1F,
    data3: 0x4A95,
    data4: [0x9B, 0x3C, 0x7D, 0x2E, 0x5F, 0x1A, 0x4B, 0x02],
};

/// Display attribute GUID for `PreeditStyle::Underline` (active reading / converted spans).
pub const GUID_DISPLAY_ATTR_INPUT: RawGuid = RawGuid {
    data1: 0x8C4D_3B2A,
    data2: 0x6E1F,
    data3: 0x4A95,
    data4: [0x9B, 0x3C, 0x7D, 0x2E, 0x5F, 0x1A, 0x4B, 0x10],
};

/// Display attribute GUID for `PreeditStyle::Selected` (focused segment during conversion).
pub const GUID_DISPLAY_ATTR_SELECTED: RawGuid = RawGuid {
    data1: 0x8C4D_3B2A,
    data2: 0x6E1F,
    data3: 0x4A95,
    data4: [0x9B, 0x3C, 0x7D, 0x2E, 0x5F, 0x1A, 0x4B, 0x11],
};

/// Display attribute GUID for `PreeditStyle::Ambiguous` (refiner-flagged uncertain segment).
pub const GUID_DISPLAY_ATTR_AMBIGUOUS: RawGuid = RawGuid {
    data1: 0x8C4D_3B2A,
    data2: 0x6E1F,
    data3: 0x4A95,
    data4: [0x9B, 0x3C, 0x7D, 0x2E, 0x5F, 0x1A, 0x4B, 0x12],
};

/// Language-bar item instance GUID: `{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B20}`.
///
/// Identifies the Nayuta language-bar button independently of [`GUID_LBI_INPUTMODE`], which the
/// button reports as its item GUID so the Windows 10/11 taskbar input indicator renders it.
pub const GUID_NAYUTA_LANGBAR_ITEM: RawGuid = RawGuid {
    data1: 0x8C4D_3B2A,
    data2: 0x6E1F,
    data3: 0x4A95,
    data4: [0x9B, 0x3C, 0x7D, 0x2E, 0x5F, 0x1A, 0x4B, 0x20],
};

/// Japanese (Japan) Windows LANGID (`MAKELANGID(LANG_JAPANESE, SUBLANG_DEFAULT)`).
pub const LANGID_JAPANESE: u16 = 0x0411;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_are_distinct_and_format_as_registry_strings() {
        let all = [
            CLSID_NAYUTA_TEXT_SERVICE,
            GUID_NAYUTA_PROFILE,
            GUID_DISPLAY_ATTR_INPUT,
            GUID_DISPLAY_ATTR_SELECTED,
            GUID_DISPLAY_ATTR_AMBIGUOUS,
            GUID_NAYUTA_LANGBAR_ITEM,
        ];
        for i in 0..all.len() {
            let formatted = all[i].to_registry_string();
            assert_eq!(formatted.len(), 38);
            assert!(formatted.starts_with('{') && formatted.ends_with('}'));
            for j in (i + 1)..all.len() {
                assert_ne!(all[i], all[j]);
            }
        }
        assert_eq!(
            CLSID_NAYUTA_TEXT_SERVICE.to_registry_string(),
            "{8C4D3B2A-6E1F-4A95-9B3C-7D2E5F1A4B01}"
        );
    }
}
