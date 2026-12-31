#![allow(clippy::collapsible_if, non_upper_case_globals)]

use std::sync::{Arc, RwLock, Weak};

use llm_ime_fe_core::{CandidateLayout, CandidateWindowContent, CandidateWindowItem, CandidateWindowStatus};
use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderFragment, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderFragment_Impl,
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, ISelectionItemProvider,
    ISelectionItemProvider_Impl, ISelectionProvider, ISelectionProvider_Impl, NavigateDirection,
    NavigateDirection_FirstChild, NavigateDirection_LastChild, NavigateDirection_NextSibling,
    NavigateDirection_Parent, NavigateDirection_PreviousSibling, ProviderOptions,
    ProviderOptions_ClientSideProvider, StructureChangeType_ChildrenInvalidated, UiaAppendRuntimeId,
    UiaDisconnectProvider, UiaRaiseAutomationEvent, UiaRaiseStructureChangedEvent, UiaRect,
    UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE,
    UIA_HasKeyboardFocusPropertyId, UIA_IsContentElementPropertyId,
    UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_ItemStatusPropertyId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_LocalizedControlTypePropertyId, UIA_NamePropertyId,
    UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_SelectionItemIsSelectedPropertyId,
    UIA_SelectionItemPatternId, UIA_SelectionItem_ElementSelectedEventId, UIA_SelectionPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
use windows_core::{
    implement, BOOL, BSTR, ComObject, Error, HRESULT, IUnknown, IUnknownImpl, Interface, Result,
};

use crate::com_try;
use crate::dll_state::ModuleRefGuard;

pub type UiaSelectionCallback = Arc<dyn Fn(usize) + Send + Sync>;

fn element_not_available() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

fn string_variant(text: &str) -> VARIANT {
    VARIANT::from(BSTR::from(text))
}

fn bool_variant(flag: bool) -> VARIANT {
    VARIANT::from(flag)
}

fn int_variant(value: i32) -> VARIANT {
    VARIANT::from(value)
}

fn runtime_id_array(id: i32) -> Result<*mut SAFEARRAY> {
    let sa = unsafe { SafeArrayCreateVector(VT_I4, 0, 2) };
    if sa.is_null() {
        return Err(Error::from_hresult(E_OUTOFMEMORY));
    }
    let mut index = 0i32;
    let prefix = UiaAppendRuntimeId as i32;
    if let Err(err) = unsafe {
        SafeArrayPutElement(
            sa,
            &index,
            &prefix as *const i32 as *const std::ffi::c_void,
        )
    } {
        unsafe {
            let _ = SafeArrayDestroy(sa);
        }
        return Err(err);
    }
    index = 1;
    if let Err(err) = unsafe {
        SafeArrayPutElement(sa, &index, &id as *const i32 as *const std::ffi::c_void)
    } {
        unsafe {
            let _ = SafeArrayDestroy(sa);
        }
        return Err(err);
    }
    Ok(sa)
}

fn empty_provider_array() -> Result<*mut SAFEARRAY> {
    let sa = unsafe { SafeArrayCreateVector(VT_UNKNOWN, 0, 0) };
    if sa.is_null() {
        return Err(Error::from_hresult(E_OUTOFMEMORY));
    }
    Ok(sa)
}

fn root_name(content: &CandidateWindowContent) -> String {
    match content.status {
        CandidateWindowStatus::Loading => "LLM IME 正在获取候选".to_string(),
        CandidateWindowStatus::Offline => "LLM IME 后端离线，Enter 上屏拼音".to_string(),
        CandidateWindowStatus::Ready => {
            let mut name = format!("LLM IME 候选，共 {} 项", content.total_count);
            for item in &content.items {
                if item.candidate_index == content.selected_index {
                    name.push_str(&format!("，当前 {}. {}", item.number, item.word));
                    break;
                }
            }
            name
        }
    }
}

fn hwnd_from_raw(raw: isize) -> Option<HWND> {
    if raw == 0 {
        None
    } else {
        let h = HWND(raw as *mut std::ffi::c_void);
        if h.is_invalid() { None } else { Some(h) }
    }
}

pub(crate) struct UiaState {
    pub hwnd_raw: isize,
    pub dpi: u32,
    pub scroll_offset: f32,
    pub viewport_height: f32,
    pub content: CandidateWindowContent,
    pub layout: CandidateLayout,
    pub selection_callback: Option<UiaSelectionCallback>,
    pub destroyed: bool,
    pub items: Vec<ComObject<CandidateAccessibleItem>>,
    pub root_weak: Option<Weak<RwLock<UiaState>>>,
}

impl UiaState {
    fn new(hwnd_raw: isize) -> Self {
        Self {
            hwnd_raw,
            dpi: 96,
            scroll_offset: 0.0,
            viewport_height: 0.0,
            content: CandidateWindowContent::default(),
            layout: CandidateLayout::default(),
            selection_callback: None,
            destroyed: false,
            items: Vec::new(),
            root_weak: None,
        }
    }

    fn rebuild_items(&mut self, weak: &Weak<RwLock<UiaState>>) {
        self.items.clear();
        self.items.reserve(self.content.items.len());
        for (pos, item) in self.content.items.iter().enumerate() {
            self.items.push(ComObject::new(CandidateAccessibleItem {
                state: weak.clone(),
                item: item.clone(),
                position: pos,
                _module_ref: ModuleRefGuard::new(),
            }));
        }
    }
}

/// Raw UIA item provider (`IRawElementProviderSimple`, `IRawElementProviderFragment`,
/// `ISelectionItemProvider`). Holds only a `Weak<RwLock<UiaState>>` so use-after-destroy
/// cleanly returns `UIA_E_ELEMENTNOTAVAILABLE` with zero UAF.
///
/// Intentionally omits `Agile = false` because UIA may invoke providers cross-apartment.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    ISelectionItemProvider
)]
pub struct CandidateAccessibleItem {
    state: Weak<RwLock<UiaState>>,
    item: CandidateWindowItem,
    position: usize,
    _module_ref: ModuleRefGuard,
}

impl CandidateAccessibleItem {
    pub fn candidate_index(&self) -> usize {
        self.item.candidate_index
    }

    fn upgrade_state(&self) -> Result<Arc<RwLock<UiaState>>> {
        let arc = self.state.upgrade().ok_or_else(element_not_available)?;
        let destroyed = arc.read().map(|g| g.destroyed).unwrap_or(true);
        if destroyed {
            return Err(element_not_available());
        }
        Ok(arc)
    }

    fn parent_root_object(&self) -> Result<ComObject<CandidateAccessibilityRoot>> {
        let arc = self.upgrade_state()?;
        Ok(ComObject::new(CandidateAccessibilityRoot {
            state: arc,
            _module_ref: ModuleRefGuard::new(),
        }))
    }
}

impl IRawElementProviderSimple_Impl for CandidateAccessibleItem_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ClientSideProvider)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> Result<IUnknown> {
        com_try!({
            let _ = self.upgrade_state()?;
            if patternid == UIA_SelectionItemPatternId {
                let provider: ISelectionItemProvider = self.to_interface();
                Ok(provider.cast()?)
            } else {
                Err(Error::from_hresult(HRESULT(0)))
            }
        })
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> Result<VARIANT> {
        com_try!({
            let arc = self.upgrade_state()?;
            let guard = arc.read().map_err(|_| element_not_available())?;
            if guard.destroyed {
                return Err(element_not_available());
            }
            let val = match propertyid {
                UIA_NamePropertyId => {
                    string_variant(&format!("{}. {}", self.item.number, self.item.word))
                }
                UIA_AutomationIdPropertyId => {
                    string_variant(&format!("IME_Candidate_Item_{}", self.item.candidate_index))
                }
                UIA_ControlTypePropertyId => int_variant(UIA_ListItemControlTypeId.0),
                UIA_LocalizedControlTypePropertyId => string_variant("候选"),
                UIA_IsOffscreenPropertyId => {
                    let mut offscreen = hwnd_from_raw(guard.hwnd_raw)
                        .map(|h| unsafe { !IsWindowVisible(h).as_bool() })
                        .unwrap_or(true);
                    if let Some(item_layout) = guard.layout.items.get(self.position) {
                        if guard.viewport_height > 0.0 {
                            let bounds = item_layout.bounds;
                            offscreen = offscreen
                                || bounds.bottom <= guard.scroll_offset
                                || bounds.top >= guard.scroll_offset + guard.viewport_height;
                        }
                    }
                    bool_variant(offscreen)
                }
                UIA_HasKeyboardFocusPropertyId | UIA_IsKeyboardFocusablePropertyId => {
                    bool_variant(false)
                }
                UIA_IsEnabledPropertyId
                | UIA_IsControlElementPropertyId
                | UIA_IsContentElementPropertyId => bool_variant(true),
                UIA_SelectionItemIsSelectedPropertyId => {
                    bool_variant(self.item.candidate_index == guard.content.selected_index)
                }
                _ => VARIANT::default(),
            };
            Ok(val)
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::from_hresult(HRESULT(0)))
    }
}

impl IRawElementProviderFragment_Impl for CandidateAccessibleItem_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        com_try!({
            let arc = self.upgrade_state()?;
            match direction {
                NavigateDirection_Parent => {
                    let root = ComObject::new(CandidateAccessibilityRoot {
                        state: arc,
                        _module_ref: ModuleRefGuard::new(),
                    });
                    Ok(root.to_interface())
                }
                NavigateDirection_NextSibling => {
                    let guard = arc.read().map_err(|_| element_not_available())?;
                    if let Some(item) = guard.items.get(self.position + 1) {
                        Ok(item.to_interface())
                    } else {
                        Err(Error::from_hresult(HRESULT(0)))
                    }
                }
                NavigateDirection_PreviousSibling => {
                    if self.position == 0 {
                        return Err(Error::from_hresult(HRESULT(0)));
                    }
                    let guard = arc.read().map_err(|_| element_not_available())?;
                    if let Some(item) = guard.items.get(self.position - 1) {
                        Ok(item.to_interface())
                    } else {
                        Err(Error::from_hresult(HRESULT(0)))
                    }
                }
                _ => Err(Error::from_hresult(HRESULT(0))),
            }
        })
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        com_try!({
            let _ = self.upgrade_state()?;
            runtime_id_array((self.item.candidate_index + 1) as i32)
        })
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        com_try!({
            let arc = self.upgrade_state()?;
            let guard = arc.read().map_err(|_| element_not_available())?;
            if guard.destroyed {
                return Err(element_not_available());
            }
            let Some(item_layout) = guard.layout.items.get(self.position) else {
                return Err(Error::from_hresult(E_FAIL));
            };
            let bounds = item_layout.bounds;
            let scale = guard.dpi.max(1) as f64 / 96.0;
            let mut origin = POINT::default();
            if let Some(hwnd) = hwnd_from_raw(guard.hwnd_raw) {
                unsafe {
                    let _ = ClientToScreen(hwnd, &mut origin);
                }
            }
            Ok(UiaRect {
                left: origin.x as f64 + bounds.left as f64 * scale,
                top: origin.y as f64 + (bounds.top - guard.scroll_offset) as f64 * scale,
                width: (bounds.right - bounds.left) as f64 * scale,
                height: (bounds.bottom - bounds.top) as f64 * scale,
            })
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        com_try!({
            let _ = self.upgrade_state()?;
            empty_provider_array()
        })
    }

    fn SetFocus(&self) -> Result<()> {
        com_try!({
            let _ = self.upgrade_state()?;
            Ok(())
        })
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        com_try!({
            let root = self.parent_root_object()?;
            Ok(root.to_interface())
        })
    }
}

impl ISelectionItemProvider_Impl for CandidateAccessibleItem_Impl {
    fn Select(&self) -> Result<()> {
        com_try!({
            let arc = self.upgrade_state()?;
            let (cb, selected_item) = {
                let mut guard = arc.write().map_err(|_| element_not_available())?;
                if guard.destroyed {
                    return Err(element_not_available());
                }
                guard.content.selected_index = self.item.candidate_index;
                let cb = guard.selection_callback.clone();
                let found = guard
                    .items
                    .iter()
                    .find(|i| i.item.candidate_index == self.item.candidate_index)
                    .cloned();
                (cb, found)
            };
            if let Some(cb) = cb {
                cb(self.item.candidate_index);
            }
            if let Some(item_obj) = selected_item {
                let simple: IRawElementProviderSimple = item_obj.to_interface();
                unsafe {
                    let _ = UiaRaiseAutomationEvent(
                        &simple,
                        UIA_SelectionItem_ElementSelectedEventId,
                    );
                }
            }
            Ok(())
        })
    }

    fn AddToSelection(&self) -> Result<()> {
        self.Select()
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        com_try!({
            let _ = self.upgrade_state()?;
            Ok(())
        })
    }

    fn IsSelected(&self) -> Result<BOOL> {
        com_try!({
            let arc = self.upgrade_state()?;
            let guard = arc.read().map_err(|_| element_not_available())?;
            if guard.destroyed {
                return Err(element_not_available());
            }
            Ok((self.item.candidate_index == guard.content.selected_index).into())
        })
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        com_try!({
            let root = self.parent_root_object()?;
            Ok(root.to_interface())
        })
    }
}

/// Raw UIA root provider (`IRawElementProviderSimple`, `IRawElementProviderFragment`,
/// `IRawElementProviderFragmentRoot`, `ISelectionProvider`).
///
/// Intentionally omits `Agile = false` because UIA may invoke providers cross-apartment.
/// Shared state lives in `Arc<RwLock<UiaState>>`.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    ISelectionProvider
)]
pub struct CandidateAccessibilityRoot {
    state: Arc<RwLock<UiaState>>,
    _module_ref: ModuleRefGuard,
}

impl CandidateAccessibilityRoot {
    pub fn new(hwnd: Option<HWND>) -> ComObject<Self> {
        let raw = hwnd.map(|h| h.0 as isize).unwrap_or(0);
        let state = Arc::new(RwLock::new(UiaState::new(raw)));
        let weak = Arc::downgrade(&state);
        if let Ok(mut guard) = state.write() {
            guard.root_weak = Some(weak);
        }
        ComObject::new(Self {
            state,
            _module_ref: ModuleRefGuard::new(),
        })
    }

    pub fn set_hwnd(&self, hwnd: Option<HWND>) {
        if let Ok(mut guard) = self.state.write() {
            guard.hwnd_raw = hwnd.map(|h| h.0 as isize).unwrap_or(0);
        }
    }

    pub fn set_layout(
        &self,
        layout: CandidateLayout,
        dpi: u32,
        scroll_offset: f32,
        viewport_height: f32,
    ) {
        if let Ok(mut guard) = self.state.write() {
            guard.layout = layout;
            guard.dpi = dpi.max(96);
            guard.scroll_offset = scroll_offset;
            guard.viewport_height = viewport_height;
        }
    }

    pub fn set_content(this: &ComObject<Self>, content: CandidateWindowContent) {
        let (selected_item, notify_structure) = {
            let Ok(mut guard) = this.state.write() else {
                return;
            };
            if guard.destroyed {
                return;
            }
            let prev_sel = guard.content.selected_index;
            guard.content = content;
            let weak = guard
                .root_weak
                .clone()
                .unwrap_or_else(|| Arc::downgrade(&this.state));
            guard.rebuild_items(&weak);
            let sel_obj = if prev_sel != guard.content.selected_index {
                guard
                    .items
                    .iter()
                    .find(|i| i.item.candidate_index == guard.content.selected_index)
                    .cloned()
            } else {
                None
            };
            (sel_obj, true)
        };

        if let Some(item_obj) = selected_item {
            let simple: IRawElementProviderSimple = item_obj.to_interface();
            unsafe {
                let _ = UiaRaiseAutomationEvent(&simple, UIA_SelectionItem_ElementSelectedEventId);
            }
        }
        if notify_structure {
            let root_simple: IRawElementProviderSimple = this.to_interface();
            let mut runtime_id = 1i32;
            unsafe {
                let _ = UiaRaiseStructureChangedEvent(
                    &root_simple,
                    StructureChangeType_ChildrenInvalidated,
                    &mut runtime_id,
                    1,
                );
            }
        }
    }

    pub fn set_selection_callback(&self, cb: Option<UiaSelectionCallback>) {
        if let Ok(mut guard) = self.state.write() {
            guard.selection_callback = cb;
        }
    }

    /// Marks shared state destroyed, clears callbacks and items, and calls `UiaDisconnectProvider`.
    pub fn disconnect(this: &ComObject<Self>) {
        if let Ok(mut guard) = this.state.write() {
            guard.destroyed = true;
            guard.hwnd_raw = 0;
            guard.selection_callback = None;
            guard.items.clear();
        }
        let simple: IRawElementProviderSimple = this.to_interface();
        unsafe {
            let _ = UiaDisconnectProvider(&simple);
        }
    }

    pub fn is_destroyed(&self) -> bool {
        self.state.read().map(|g| g.destroyed).unwrap_or(true)
    }

    fn ensure_alive(&self) -> Result<()> {
        if self.is_destroyed() {
            Err(element_not_available())
        } else {
            Ok(())
        }
    }
}

impl IRawElementProviderSimple_Impl for CandidateAccessibilityRoot_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ClientSideProvider)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> Result<IUnknown> {
        com_try!({
            self.ensure_alive()?;
            if patternid == UIA_SelectionPatternId {
                let provider: ISelectionProvider = self.to_interface();
                Ok(provider.cast()?)
            } else {
                Err(Error::from_hresult(HRESULT(0)))
            }
        })
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> Result<VARIANT> {
        com_try!({
            let guard = self.state.read().map_err(|_| element_not_available())?;
            if guard.destroyed {
                return Err(element_not_available());
            }
            let val = match propertyid {
                UIA_NamePropertyId => string_variant(&root_name(&guard.content)),
                UIA_AutomationIdPropertyId => string_variant("IME_Candidate_Window"),
                UIA_ControlTypePropertyId => int_variant(UIA_ListControlTypeId.0),
                UIA_LocalizedControlTypePropertyId => string_variant("候选列表"),
                UIA_IsOffscreenPropertyId => {
                    let offscreen = hwnd_from_raw(guard.hwnd_raw)
                        .map(|h| unsafe { !IsWindowVisible(h).as_bool() })
                        .unwrap_or(true);
                    bool_variant(offscreen)
                }
                UIA_HasKeyboardFocusPropertyId | UIA_IsKeyboardFocusablePropertyId => {
                    bool_variant(false)
                }
                UIA_IsEnabledPropertyId
                | UIA_IsControlElementPropertyId
                | UIA_IsContentElementPropertyId => bool_variant(true),
                UIA_ItemStatusPropertyId => {
                    let status = match guard.content.status {
                        CandidateWindowStatus::Loading => "loading",
                        CandidateWindowStatus::Offline => "offline",
                        CandidateWindowStatus::Ready => "ready",
                    };
                    string_variant(status)
                }
                _ => VARIANT::default(),
            };
            Ok(val)
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::from_hresult(HRESULT(0)))
    }
}

impl IRawElementProviderFragment_Impl for CandidateAccessibilityRoot_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        com_try!({
            let guard = self.state.read().map_err(|_| element_not_available())?;
            if guard.destroyed {
                return Err(element_not_available());
            }
            let item = match direction {
                NavigateDirection_FirstChild => guard.items.first().cloned(),
                NavigateDirection_LastChild => guard.items.last().cloned(),
                _ => None,
            };
            match item {
                Some(obj) => Ok(obj.to_interface()),
                None => Err(Error::from_hresult(HRESULT(0))),
            }
        })
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        com_try!({
            self.ensure_alive()?;
            runtime_id_array(0)
        })
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        com_try!({
            let guard = self.state.read().map_err(|_| element_not_available())?;
            if guard.destroyed {
                return Err(element_not_available());
            }
            let mut bounds = RECT::default();
            if let Some(hwnd) = hwnd_from_raw(guard.hwnd_raw) {
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut bounds);
                }
            }
            Ok(UiaRect {
                left: bounds.left as f64,
                top: bounds.top as f64,
                width: (bounds.right - bounds.left) as f64,
                height: (bounds.bottom - bounds.top) as f64,
            })
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        com_try!({
            self.ensure_alive()?;
            empty_provider_array()
        })
    }

    fn SetFocus(&self) -> Result<()> {
        com_try!({
            self.ensure_alive()?;
            Ok(())
        })
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        com_try!({
            self.ensure_alive()?;
            Ok(self.to_interface())
        })
    }
}

impl IRawElementProviderFragmentRoot_Impl for CandidateAccessibilityRoot_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        com_try!({
            let guard = self.state.read().map_err(|_| element_not_available())?;
            if guard.destroyed {
                return Err(element_not_available());
            }
            let mut bounds = RECT::default();
            if let Some(hwnd) = hwnd_from_raw(guard.hwnd_raw) {
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut bounds);
                }
            }
            if x >= bounds.left as f64
                && x < bounds.right as f64
                && y >= bounds.top as f64
                && y < bounds.bottom as f64
            {
                Ok(self.to_interface())
            } else {
                Err(Error::from_hresult(HRESULT(0)))
            }
        })
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        Err(Error::from_hresult(HRESULT(0)))
    }
}

impl ISelectionProvider_Impl for CandidateAccessibilityRoot_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        com_try!({
            let selected = {
                let guard = self.state.read().map_err(|_| element_not_available())?;
                if guard.destroyed {
                    return Err(element_not_available());
                }
                guard
                    .items
                    .iter()
                    .find(|i| i.item.candidate_index == guard.content.selected_index)
                    .cloned()
            };
            let Some(item_obj) = selected else {
                return empty_provider_array();
            };
            let sa = unsafe { SafeArrayCreateVector(VT_UNKNOWN, 0, 1) };
            if sa.is_null() {
                return Err(Error::from_hresult(E_OUTOFMEMORY));
            }
            let simple: IRawElementProviderSimple = item_obj.to_interface();
            let index = 0i32;
            // `SafeArrayPutElement` for `VT_UNKNOWN` requires the raw interface pointer itself,
            // NOT `&simple`.
            if let Err(err) = unsafe { SafeArrayPutElement(sa, &index, simple.as_raw()) } {
                unsafe {
                    let _ = SafeArrayDestroy(sa);
                }
                return Err(err);
            }
            Ok(sa)
        })
    }

    fn CanSelectMultiple(&self) -> Result<BOOL> {
        com_try!({
            self.ensure_alive()?;
            Ok(false.into())
        })
    }

    fn IsSelectionRequired(&self) -> Result<BOOL> {
        com_try!({
            self.ensure_alive()?;
            Ok(true.into())
        })
    }
}
