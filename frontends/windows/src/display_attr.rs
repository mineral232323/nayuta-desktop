//! TSF display attributes for the three preedit styles.
//!
//! TSF applications do not accept arbitrary colours from a text service: they ask the service's
//! `ITfDisplayAttributeProvider` for a [`ITfDisplayAttributeInfo`] per registered display attribute
//! GUID and render the returned [`TF_DISPLAYATTRIBUTE`]. The service therefore exposes exactly the
//! styles `nayuta-daemon` marks its preedit spans with.

// COM vtable methods are safe Rust functions that receive raw pointers from the TSF runtime, so
// checking them for null is the caller's job; clippy's raw-pointer rule cannot know that.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicUsize, Ordering};

use windows::core::{implement, Error, Result, BSTR, GUID};
use windows::Win32::Foundation::{COLORREF, E_INVALIDARG, E_POINTER, FALSE, S_FALSE, TRUE};
use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT};
use windows::Win32::UI::TextServices::{
    IEnumTfDisplayAttributeInfo, IEnumTfDisplayAttributeInfo_Impl, ITfDisplayAttributeInfo,
    ITfDisplayAttributeInfo_Impl, TF_ATTR_FIXEDCONVERTED, TF_ATTR_INPUT, TF_ATTR_TARGET_CONVERTED,
    TF_CT_COLORREF, TF_CT_NONE, TF_CT_SYSCOLOR, TF_DA_COLOR, TF_DA_COLOR_0, TF_DISPLAYATTRIBUTE,
    TF_LS_SOLID, TF_LS_SQUIGGLE,
};

use crate::guids::{
    GUID_DISPLAY_ATTR_AMBIGUOUS, GUID_DISPLAY_ATTR_INPUT, GUID_DISPLAY_ATTR_SELECTED,
};

/// The three display attribute styles the service provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Active reading / freshly typed text: thin solid underline.
    Input,
    /// Focused candidate segment: bold solid underline in the system highlight colours.
    Selected,
    /// Segment the refiner flagged as a probable mis-conversion: squiggly underline.
    Ambiguous,
}

/// All styles, in the order the enumerator hands them out.
const STYLES: [Style; 3] = [Style::Input, Style::Selected, Style::Ambiguous];

impl Style {
    /// TSF GUID of this style.
    pub fn guid(self) -> GUID {
        match self {
            Style::Input => GUID_DISPLAY_ATTR_INPUT.to_windows(),
            Style::Selected => GUID_DISPLAY_ATTR_SELECTED.to_windows(),
            Style::Ambiguous => GUID_DISPLAY_ATTR_AMBIGUOUS.to_windows(),
        }
    }

    /// Style for a display attribute GUID, if it belongs to the service.
    pub fn from_guid(guid: &GUID) -> Option<Style> {
        STYLES.into_iter().find(|style| style.guid() == *guid)
    }

    /// Description shown in TSF configuration UI (e.g. the language bar).
    pub fn description(self) -> &'static str {
        match self {
            Style::Input => "Nayuta input",
            Style::Selected => "Nayuta selected",
            Style::Ambiguous => "Nayuta ambiguous",
        }
    }

    /// The visual attribute TSF renders for this style.
    pub fn attribute(self) -> TF_DISPLAYATTRIBUTE {
        match self {
            Style::Input => TF_DISPLAYATTRIBUTE {
                crText: TF_DA_COLOR {
                    r#type: TF_CT_NONE,
                    Anonymous: TF_DA_COLOR_0 { nIndex: 0 },
                },
                crBk: TF_DA_COLOR {
                    r#type: TF_CT_NONE,
                    Anonymous: TF_DA_COLOR_0 { nIndex: 0 },
                },
                lsStyle: TF_LS_SOLID,
                fBoldLine: FALSE,
                crLine: TF_DA_COLOR {
                    r#type: TF_CT_NONE,
                    Anonymous: TF_DA_COLOR_0 { nIndex: 0 },
                },
                bAttr: TF_ATTR_INPUT,
            },
            Style::Selected => TF_DISPLAYATTRIBUTE {
                crText: system_color(COLOR_HIGHLIGHTTEXT.0),
                crBk: system_color(COLOR_HIGHLIGHT.0),
                lsStyle: TF_LS_SOLID,
                fBoldLine: TRUE,
                crLine: system_color(COLOR_HIGHLIGHTTEXT.0),
                bAttr: TF_ATTR_TARGET_CONVERTED,
            },
            Style::Ambiguous => TF_DISPLAYATTRIBUTE {
                crText: TF_DA_COLOR {
                    r#type: TF_CT_NONE,
                    Anonymous: TF_DA_COLOR_0 { nIndex: 0 },
                },
                crBk: TF_DA_COLOR {
                    r#type: TF_CT_NONE,
                    Anonymous: TF_DA_COLOR_0 { nIndex: 0 },
                },
                lsStyle: TF_LS_SQUIGGLE,
                fBoldLine: FALSE,
                // `cr` is a literal `RGB` triple, so the type must be `TF_CT_COLORREF`; under
                // `TF_CT_SYSCOLOR` the value would be read as a system colour index instead.
                crLine: TF_DA_COLOR {
                    r#type: TF_CT_COLORREF,
                    Anonymous: TF_DA_COLOR_0 {
                        cr: COLORREF(0x0000_00FF),
                    },
                },
                bAttr: TF_ATTR_FIXEDCONVERTED,
            },
        }
    }
}

fn system_color(index: i32) -> TF_DA_COLOR {
    TF_DA_COLOR {
        r#type: TF_CT_SYSCOLOR,
        Anonymous: TF_DA_COLOR_0 { nIndex: index },
    }
}

/// `ITfDisplayAttributeInfo` for one [`Style`].
#[derive(Debug, Clone, Copy)]
#[implement(ITfDisplayAttributeInfo)]
pub struct DisplayAttributeInfo {
    style: Style,
}

impl DisplayAttributeInfo {
    /// Attribute info instance; convert with `.into()` to get the COM interface.
    pub fn new(style: Style) -> Self {
        DisplayAttributeInfo { style }
    }
}

impl ITfDisplayAttributeInfo_Impl for DisplayAttributeInfo_Impl {
    fn GetGUID(&self) -> Result<GUID> {
        Ok(self.style.guid())
    }

    fn GetDescription(&self) -> Result<BSTR> {
        Ok(BSTR::from(self.style.description()))
    }

    fn GetAttributeInfo(&self, pda: *mut TF_DISPLAYATTRIBUTE) -> Result<()> {
        if pda.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        unsafe { *pda = self.style.attribute() };
        Ok(())
    }

    fn SetAttributeInfo(&self, _pda: *const TF_DISPLAYATTRIBUTE) -> Result<()> {
        // The service owns its palette; TSF configuration UI cannot override it.
        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        Ok(())
    }
}

/// `IEnumTfDisplayAttributeInfo` over [`STYLES`].
#[derive(Debug)]
#[implement(IEnumTfDisplayAttributeInfo)]
pub struct EnumDisplayAttributeInfo {
    index: AtomicUsize,
}

impl EnumDisplayAttributeInfo {
    /// Enumerator positioned before the first style.
    pub fn new() -> Self {
        EnumDisplayAttributeInfo {
            index: AtomicUsize::new(0),
        }
    }

    /// Attribute info for `guid`, when the GUID belongs to the service.
    pub fn find(&self, guid: &GUID) -> Option<ITfDisplayAttributeInfo> {
        let style = Style::from_guid(guid)?;
        Some(DisplayAttributeInfo::new(style).into())
    }
}

impl Default for EnumDisplayAttributeInfo {
    fn default() -> Self {
        Self::new()
    }
}

impl IEnumTfDisplayAttributeInfo_Impl for EnumDisplayAttributeInfo_Impl {
    fn Clone(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        let clone = EnumDisplayAttributeInfo {
            index: AtomicUsize::new(self.index.load(Ordering::Acquire)),
        };
        Ok(clone.into())
    }

    fn Next(
        &self,
        ulcount: u32,
        rginfo: *mut Option<ITfDisplayAttributeInfo>,
        pcfetched: *mut u32,
    ) -> Result<()> {
        // COM allows `pcfetched` to be null when exactly one item is requested.
        if rginfo.is_null() || ulcount == 0 || (pcfetched.is_null() && ulcount > 1) {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let start = self.index.load(Ordering::Acquire);
        let mut fetched = 0u32;
        while fetched < ulcount && (start + fetched as usize) < STYLES.len() {
            let style = STYLES[start + fetched as usize];
            let info: ITfDisplayAttributeInfo = DisplayAttributeInfo::new(style).into();
            unsafe { rginfo.add(fetched as usize).write(Some(info)) };
            fetched += 1;
        }
        self.index
            .store(start + fetched as usize, Ordering::Release);
        if !pcfetched.is_null() {
            unsafe { *pcfetched = fetched };
        }
        if fetched < ulcount {
            // S_FALSE: fewer items than requested, which TSF expects at the end of the list.
            return Err(Error::from_hresult(S_FALSE));
        }
        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        self.index.store(0, Ordering::Release);
        Ok(())
    }

    fn Skip(&self, ulcount: u32) -> Result<()> {
        let start = self.index.load(Ordering::Acquire);
        let next = start.saturating_add(ulcount as usize);
        self.index.store(next, Ordering::Release);
        if next > STYLES.len() {
            return Err(Error::from_hresult(S_FALSE));
        }
        Ok(())
    }
}

/// Fresh enumerator over the service's display attributes.
pub fn enumerator() -> IEnumTfDisplayAttributeInfo {
    EnumDisplayAttributeInfo::new().into()
}
