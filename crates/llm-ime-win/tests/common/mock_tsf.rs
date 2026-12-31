#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use llm_ime_win::StaCell;
use windows::Win32::Foundation::{
    E_INVALIDARG, E_NOTIMPL, E_POINTER, HWND, LPARAM, POINT, RECT, S_OK, WPARAM,
};
use windows::Win32::System::Com::{IDataObject, IEnumGUID};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, GUID_PROP_ATTRIBUTE, IEnumITfCompositionView,
    IEnumTfContextViews, IEnumTfContexts, IEnumTfDocumentMgrs, IEnumTfFunctionProviders,
    IEnumTfLangBarItems, IEnumTfProperties, IEnumTfRanges, IEnumTfUIElements,
    INSERT_TEXT_AT_SELECTION_FLAGS, ITfCompartment, ITfCompartmentEventSink, ITfCompartmentMgr,
    ITfCompartmentMgr_Impl, ITfCompartment_Impl, ITfComposition, ITfCompositionSink,
    ITfCompositionSink_Impl, ITfCompositionView, ITfComposition_Impl, ITfContext,
    ITfContextComposition, ITfContextComposition_Impl, ITfContextView, ITfContextView_Impl,
    ITfContext_Impl, ITfDocumentMgr, ITfDocumentMgr_Impl, ITfEditSession, ITfFunctionProvider,
    ITfInsertAtSelection, ITfInsertAtSelection_Impl, ITfKeyEventSink, ITfKeystrokeMgr,
    ITfKeystrokeMgr_Impl, ITfLangBarItem, ITfLangBarItemMgr, ITfLangBarItemMgr_Impl,
    ITfLangBarItemSink, ITfProperty, ITfPropertyStore, ITfProperty_Impl, ITfRange,
    ITfRangeBackup, ITfRange_Impl, ITfReadOnlyProperty, ITfReadOnlyProperty_Impl, ITfSource,
    ITfSourceSingle, ITfSourceSingle_Impl, ITfSource_Impl, ITfThreadMgr, ITfThreadMgr_Impl,
    ITfUIElement, ITfUIElementMgr, ITfUIElementMgr_Impl, TF_ANCHOR_END,
    TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_ES_READ, TF_ES_READWRITE, TF_ES_SYNC, TF_HALTCOND,
    TF_IAS_QUERYONLY, TF_LANGBARITEMINFO, TF_PRESERVEDKEY, TF_SELECTION, TS_STATUS, TfAnchor,
    TfGravity, TfShiftDir,
};
use windows_core::{
    BOOL, BSTR, ComObject, Error, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, OutRef, PCWSTR,
    PWSTR, Ref, Result, implement,
};

pub type SharedDoc = Arc<StaCell<RefCell<MockDocument>>>;

/// Shared mutable state for an in-memory mock TSF document.
///
/// Includes injectable `HRESULT` fault switches so both `composition_tests` and
/// `text_service_tests` can simulate `TF_E_NOLOCK`, `E_FAIL`, `TF_E_DISCONNECTED`,
/// `TF_E_NOOBJECT`, `TF_E_INVALIDVIEW`, and synchronous reentrant callbacks.
#[derive(Default)]
pub struct MockDocument {
    pub text: Vec<u16>,
    pub composition_base: Vec<u16>,
    pub attribute: i32,
    pub attribute_set_count: u32,
    pub attribute_clear_count: u32,
    pub selections: u32,
    pub collapses: u32,
    pub ended: u32,
    pub last_composition: Option<ITfComposition>,
    pub document_mgr: Option<ITfDocumentMgr>,
    pub caret: RECT,
    pub caret_clipped: bool,
    pub view_window: HWND,

    // Injectable fault switches
    pub edit_hr: HRESULT,
    pub get_range_hr: HRESULT,
    pub set_text_hr: HRESULT,
    pub start_composition_hr: HRESULT,
    pub end_hr: HRESULT,
    pub caret_hr: HRESULT,
    pub return_replacement_range: bool,

    // Recorded operations / reentrancy hooks
    pub suppress_end_callback: bool,
    pub fail_next_get_range_once: Option<HRESULT>,
    pub fail_next_set_text_once: Option<HRESULT>,
}

impl MockDocument {
    pub fn new() -> SharedDoc {
        Arc::new(StaCell::new(RefCell::new(Self {
            caret: RECT {
                left: 100,
                top: 200,
                right: 120,
                bottom: 220,
            },
            ..Self::default()
        })))
    }

    pub fn text_string(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }
}

/// Top-level mock TSF host bundle providing `ITfThreadMgr`, `ITfDocumentMgr`,
/// `ITfContext`, `ITfKeystrokeMgr`, `ITfCompartmentMgr`, `ITfLangBarItemMgr`,
/// `ITfUIElementMgr`, and shared `MockDocument` state.
pub struct MockTsfHost {
    pub document: SharedDoc,
    pub context: ITfContext,
    pub document_mgr: ITfDocumentMgr,
    pub thread_mgr: ITfThreadMgr,
    pub keystroke_mgr: ITfKeystrokeMgr,
    pub compartment_mgr: ITfCompartmentMgr,
    pub langbar_mgr: ITfLangBarItemMgr,
    pub ui_element_mgr: ITfUIElementMgr,
    tm_obj: ComObject<MockThreadMgr>,
}

impl MockTsfHost {
    pub fn new() -> Self {
        let document = MockDocument::new();
        let context: ITfContext = MockContext::new(Arc::clone(&document)).into();
        let document_mgr: ITfDocumentMgr = MockDocumentMgr::new(Some(context.clone())).into();
        document.get().unwrap().borrow_mut().document_mgr = Some(document_mgr.clone());

        let tm_obj = ComObject::new(MockThreadMgr::with_focus(Some(document_mgr.clone())));
        let thread_mgr: ITfThreadMgr = tm_obj.to_interface();
        let keystroke_mgr: ITfKeystrokeMgr = tm_obj.to_interface();
        let compartment_mgr: ITfCompartmentMgr = tm_obj.to_interface();
        let langbar_mgr: ITfLangBarItemMgr = tm_obj.to_interface();
        let ui_element_mgr: ITfUIElementMgr = tm_obj.to_interface();

        // Default OPENCLOSE to 1 (keyboard open), matching Windows TSF default.
        if let Ok(open_comp) =
            unsafe { compartment_mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) }
        {
            let one = VARIANT::from(1i32);
            let _ = unsafe { open_comp.SetValue(1, &one) };
        }

        Self {
            document,
            context,
            document_mgr,
            thread_mgr,
            keystroke_mgr,
            compartment_mgr,
            langbar_mgr,
            ui_element_mgr,
            tm_obj,
        }
    }

    pub fn doc(&self) -> &RefCell<MockDocument> {
        self.document.get().expect("MockTsfHost accessed off STA thread")
    }

    pub fn document_text(&self) -> String {
        self.doc().borrow().text_string()
    }

    pub fn preserved_keys(&self) -> Vec<(GUID, TF_PRESERVEDKEY)> {
        self.tm_obj.preserved_keys()
    }
}

impl Default for MockTsfHost {
    fn default() -> Self {
        Self::new()
    }
}

fn hr_to_result(hr: HRESULT) -> Result<()> {
    if hr.is_err() {
        Err(Error::from_hresult(hr))
    } else {
        Ok(())
    }
}

fn read_variant_i4(pvarvalue: *const VARIANT) -> Result<i32> {
    if pvarvalue.is_null() {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let var = unsafe { &*pvarvalue };
    let vt = unsafe { var.Anonymous.Anonymous.vt };
    if vt != VT_I4 {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    Ok(unsafe { var.Anonymous.Anonymous.Anonymous.lVal })
}

#[implement(ITfRange, Agile = false)]
pub struct MockRange {
    document: SharedDoc,
    range_set_text_hr: StaCell<Cell<HRESULT>>,
}

impl MockRange {
    pub fn new(document: SharedDoc) -> Self {
        Self {
            document,
            range_set_text_hr: StaCell::new(Cell::new(S_OK)),
        }
    }

    pub fn set_text_fault(&self, hr: HRESULT) {
        if let Ok(cell) = self.range_set_text_hr.get() {
            cell.set(hr);
        }
    }
}

impl ITfRange_Impl for MockRange_Impl {
    fn GetText(
        &self,
        _ec: u32,
        _dwflags: u32,
        _pchtext: PWSTR,
        _cchmax: u32,
        _pcch: *mut u32,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn SetText(&self, _ec: u32, _dwflags: u32, pchtext: &PCWSTR, cch: i32) -> Result<()> {
        hr_to_result(self.range_set_text_hr.get()?.get())?;
        let mut doc = self.document.get()?.borrow_mut();
        if let Some(once_hr) = doc.fail_next_set_text_once.take() {
            hr_to_result(once_hr)?;
        }
        hr_to_result(doc.set_text_hr)?;

        let mut next = doc.composition_base.clone();
        if cch > 0 && !pchtext.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) };
            next.extend_from_slice(slice);
        }
        doc.text = next;
        Ok(())
    }

    fn GetFormattedText(&self, _ec: u32) -> Result<IDataObject> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetEmbedded(
        &self,
        _ec: u32,
        _rguidservice: *const GUID,
        _riid: *const GUID,
    ) -> Result<windows_core::IUnknown> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn InsertEmbedded(
        &self,
        _ec: u32,
        _dwflags: u32,
        _pdataobject: Ref<'_, IDataObject>,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn ShiftStart(
        &self,
        _ec: u32,
        _cchreq: i32,
        _pcch: *mut i32,
        _phalt: *const TF_HALTCOND,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn ShiftEnd(
        &self,
        _ec: u32,
        _cchreq: i32,
        _pcch: *mut i32,
        _phalt: *const TF_HALTCOND,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn ShiftStartToRange(&self, _ec: u32, _prange: Ref<'_, ITfRange>, _apos: TfAnchor) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn ShiftEndToRange(&self, _ec: u32, _prange: Ref<'_, ITfRange>, _apos: TfAnchor) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn ShiftStartRegion(&self, _ec: u32, _dir: TfShiftDir) -> Result<BOOL> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn ShiftEndRegion(&self, _ec: u32, _dir: TfShiftDir) -> Result<BOOL> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn IsEmpty(&self, _ec: u32) -> Result<BOOL> {
        Ok(self.document.get()?.borrow().text.is_empty().into())
    }

    fn Collapse(&self, _ec: u32, apos: TfAnchor) -> Result<()> {
        assert_eq!(apos, TF_ANCHOR_END, "Caret was not collapsed to TF_ANCHOR_END");
        self.document.get()?.borrow_mut().collapses += 1;
        Ok(())
    }

    fn IsEqualStart(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _apos: TfAnchor) -> Result<BOOL> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn IsEqualEnd(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _apos: TfAnchor) -> Result<BOOL> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn CompareStart(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _apos: TfAnchor) -> Result<i32> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn CompareEnd(&self, _ec: u32, _pwith: Ref<'_, ITfRange>, _apos: TfAnchor) -> Result<i32> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn AdjustForInsert(&self, _ec: u32, _cchinsert: u32) -> Result<BOOL> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetGravity(&self, _pgstart: *mut TfGravity, _pgend: *mut TfGravity) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn SetGravity(&self, _ec: u32, _gstart: TfGravity, _gend: TfGravity) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn Clone(&self) -> Result<ITfRange> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetContext(&self) -> Result<ITfContext> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

#[implement(ITfProperty, ITfReadOnlyProperty, Agile = false)]
pub struct MockProperty {
    document: SharedDoc,
}

impl MockProperty {
    pub fn new(document: SharedDoc) -> Self {
        Self { document }
    }
}

impl ITfReadOnlyProperty_Impl for MockProperty_Impl {
    fn GetType(&self) -> Result<GUID> {
        Ok(GUID_PROP_ATTRIBUTE)
    }

    fn EnumRanges(
        &self,
        _ec: u32,
        _ppenum: OutRef<'_, IEnumTfRanges>,
        _ptargetrange: Ref<'_, ITfRange>,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetValue(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<VARIANT> {
        let attr = self.document.get()?.borrow().attribute;
        Ok(VARIANT::from(attr))
    }

    fn GetContext(&self) -> Result<ITfContext> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

impl ITfProperty_Impl for MockProperty_Impl {
    fn FindRange(
        &self,
        _ec: u32,
        _prange: Ref<'_, ITfRange>,
        _pprange: OutRef<'_, ITfRange>,
        _apos: TfAnchor,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn SetValueStore(
        &self,
        _ec: u32,
        _prange: Ref<'_, ITfRange>,
        _ppropstore: Ref<'_, ITfPropertyStore>,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn SetValue(
        &self,
        _ec: u32,
        _prange: Ref<'_, ITfRange>,
        pvarvalue: *const VARIANT,
    ) -> Result<()> {
        let lval = read_variant_i4(pvarvalue)?;
        let mut doc = self.document.get()?.borrow_mut();
        doc.attribute = lval;
        doc.attribute_set_count += 1;
        Ok(())
    }

    fn Clear(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<()> {
        let mut doc = self.document.get()?.borrow_mut();
        doc.attribute = 0;
        doc.attribute_clear_count += 1;
        Ok(())
    }
}

#[implement(ITfComposition, Agile = false)]
pub struct MockComposition {
    range: StaCell<ITfRange>,
    sink: StaCell<Option<ITfCompositionSink>>,
    document: SharedDoc,
}

impl MockComposition {
    pub fn new(range: ITfRange, sink: Option<ITfCompositionSink>, document: SharedDoc) -> Self {
        if let Ok(cell) = document.get() {
            let mut doc = cell.borrow_mut();
            doc.composition_base = doc.text.clone();
        }
        Self {
            range: StaCell::new(range),
            sink: StaCell::new(sink),
            document,
        }
    }
}

impl ITfComposition_Impl for MockComposition_Impl {
    fn GetRange(&self) -> Result<ITfRange> {
        let mut doc = self.document.get()?.borrow_mut();
        if let Some(once_hr) = doc.fail_next_get_range_once.take() {
            hr_to_result(once_hr)?;
        }
        hr_to_result(doc.get_range_hr)?;
        if doc.return_replacement_range {
            drop(doc);
            let replacement: ITfRange = MockRange::new(Arc::clone(&self.document)).into();
            return Ok(replacement);
        }
        Ok(self.range.get()?.clone())
    }

    fn ShiftStart(&self, _ecwrite: u32, _pnewstart: Ref<'_, ITfRange>) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn ShiftEnd(&self, _ecwrite: u32, _pnewend: Ref<'_, ITfRange>) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn EndComposition(&self, ecwrite: u32) -> Result<()> {
        let (end_hr, suppress) = {
            let mut doc = self.document.get()?.borrow_mut();
            doc.ended += 1;
            (doc.end_hr, doc.suppress_end_callback)
        };
        hr_to_result(end_hr)?;
        if suppress {
            return Ok(());
        }
        if let Some(sink) = self.sink.get()?.as_ref() {
            let comp: ITfComposition = self.to_interface();
            unsafe {
                let _ = sink.OnCompositionTerminated(ecwrite, &comp);
            }
        }
        Ok(())
    }
}

#[implement(ITfContextView, Agile = false)]
pub struct MockContextView {
    document: SharedDoc,
}

impl MockContextView {
    pub fn new(document: SharedDoc) -> Self {
        Self { document }
    }
}

impl ITfContextView_Impl for MockContextView_Impl {
    fn GetRangeFromPoint(
        &self,
        _ec: u32,
        _ppt: *const POINT,
        _dwflags: u32,
    ) -> Result<ITfRange> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetTextExt(
        &self,
        _ec: u32,
        prange: Ref<'_, ITfRange>,
        prc: *mut RECT,
        pfclipped: *mut BOOL,
    ) -> Result<()> {
        if prange.is_none() || prc.is_null() || pfclipped.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        let doc = self.document.get()?.borrow();
        hr_to_result(doc.caret_hr)?;
        unsafe {
            *prc = doc.caret;
            *pfclipped = doc.caret_clipped.into();
        }
        Ok(())
    }

    fn GetScreenExt(&self) -> Result<RECT> {
        Ok(RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        })
    }

    fn GetWnd(&self) -> Result<HWND> {
        Ok(self.document.get()?.borrow().view_window)
    }
}

#[implement(
    ITfContext,
    ITfInsertAtSelection,
    ITfContextComposition,
    ITfCompartmentMgr,
    ITfSource,
    Agile = false
)]
pub struct MockContext {
    document: SharedDoc,
    property: StaCell<ITfProperty>,
    view: StaCell<ITfContextView>,
    compartments: StaCell<ITfCompartmentMgr>,
    next_cookie: StaCell<Cell<u32>>,
    sinks: StaCell<RefCell<HashMap<u32, IUnknown>>>,
}

impl MockContext {
    pub fn new(document: SharedDoc) -> Self {
        let property: ITfProperty = MockProperty::new(Arc::clone(&document)).into();
        let view: ITfContextView = MockContextView::new(Arc::clone(&document)).into();
        let compartments: ITfCompartmentMgr = MockCompartmentMgr::new().into();
        Self {
            document,
            property: StaCell::new(property),
            view: StaCell::new(view),
            compartments: StaCell::new(compartments),
            next_cookie: StaCell::new(Cell::new(1)),
            sinks: StaCell::new(RefCell::new(HashMap::new())),
        }
    }
}

impl ITfCompartmentMgr_Impl for MockContext_Impl {
    fn GetCompartment(&self, rguid: *const GUID) -> Result<ITfCompartment> {
        unsafe { self.compartments.get()?.GetCompartment(rguid) }
    }

    fn ClearCompartment(&self, tid: u32, rguid: *const GUID) -> Result<()> {
        unsafe { self.compartments.get()?.ClearCompartment(tid, rguid) }
    }

    fn EnumCompartments(&self) -> Result<IEnumGUID> {
        unsafe { self.compartments.get()?.EnumCompartments() }
    }
}

impl ITfSource_Impl for MockContext_Impl {
    fn AdviseSink(&self, _riid: *const GUID, punk: Ref<'_, IUnknown>) -> Result<u32> {
        let unk = punk.ok().map_err(|_| Error::from_hresult(E_INVALIDARG))?;
        let c = self.next_cookie.get()?;
        let cookie = c.get();
        c.set(cookie + 1);
        self.sinks.get()?.borrow_mut().insert(cookie, unk.clone());
        Ok(cookie)
    }

    fn UnadviseSink(&self, dwcookie: u32) -> Result<()> {
        self.sinks.get()?.borrow_mut().remove(&dwcookie);
        Ok(())
    }
}

impl ITfContext_Impl for MockContext_Impl {
    fn RequestEditSession(
        &self,
        _tid: u32,
        pes: Ref<'_, ITfEditSession>,
        dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    ) -> Result<HRESULT> {
        let session = pes.ok().map_err(|_| Error::from_hresult(E_POINTER))?;
        let edit_hr = self.document.get()?.borrow().edit_hr;
        hr_to_result(edit_hr)?;
        let flags = dwflags.0;
        assert!(
            (flags & TF_ES_SYNC.0) != 0
                && ((flags & TF_ES_READWRITE.0) != 0 || (flags & TF_ES_READ.0) != 0),
            "Document access must be a synchronous edit session"
        );
        let hr = unsafe { session.DoEditSession(42) };
        Ok(hr.into())
    }

    fn InWriteSession(&self, _tid: u32) -> Result<BOOL> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetSelection(
        &self,
        _ec: u32,
        _ulindex: u32,
        ulcount: u32,
        pselection: *mut TF_SELECTION,
        pcfetched: *mut u32,
    ) -> Result<()> {
        if pselection.is_null() || pcfetched.is_null() || ulcount == 0 {
            return Err(Error::from_hresult(E_POINTER));
        }
        let range: ITfRange = MockRange::new(Arc::clone(&self.document)).into();
        unsafe {
            (*pselection).range = std::mem::ManuallyDrop::new(Some(range));
            (*pselection).style = Default::default();
            *pcfetched = 1;
        }
        Ok(())
    }

    fn SetSelection(
        &self,
        _ec: u32,
        ulcount: u32,
        _pselection: *const TF_SELECTION,
    ) -> Result<()> {
        assert_eq!(ulcount, 1, "Unexpected TSF selection count");
        self.document.get()?.borrow_mut().selections += 1;
        Ok(())
    }

    fn GetStart(&self, _ec: u32) -> Result<ITfRange> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetEnd(&self, _ec: u32) -> Result<ITfRange> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetActiveView(&self) -> Result<ITfContextView> {
        Ok(self.view.get()?.clone())
    }

    fn EnumViews(&self) -> Result<IEnumTfContextViews> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetStatus(&self) -> Result<TS_STATUS> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetProperty(&self, guidprop: *const GUID) -> Result<ITfProperty> {
        if guidprop.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        if unsafe { *guidprop } != GUID_PROP_ATTRIBUTE {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        Ok(self.property.get()?.clone())
    }

    fn GetAppProperty(&self, _guidprop: *const GUID) -> Result<ITfReadOnlyProperty> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn TrackProperties(
        &self,
        _prgprop: *const *const GUID,
        _cprop: u32,
        _prgappprop: *const *const GUID,
        _cappprop: u32,
    ) -> Result<ITfReadOnlyProperty> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn EnumProperties(&self) -> Result<IEnumTfProperties> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        self.document
            .get()?
            .borrow()
            .document_mgr
            .clone()
            .ok_or_else(|| Error::from_hresult(E_POINTER))
    }

    fn CreateRangeBackup(&self, _ec: u32, _prange: Ref<'_, ITfRange>) -> Result<ITfRangeBackup> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

impl ITfInsertAtSelection_Impl for MockContext_Impl {
    fn InsertTextAtSelection(
        &self,
        _ec: u32,
        dwflags: INSERT_TEXT_AT_SELECTION_FLAGS,
        pchtext: &PCWSTR,
        cch: i32,
    ) -> Result<ITfRange> {
        if (dwflags.0 & TF_IAS_QUERYONLY.0) == 0 && cch > 0 && !pchtext.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) };
            self.document.get()?.borrow_mut().text.extend_from_slice(slice);
        }
        Ok(MockRange::new(Arc::clone(&self.document)).into())
    }

    fn InsertEmbeddedAtSelection(
        &self,
        _ec: u32,
        _dwflags: u32,
        _pdataobject: Ref<'_, IDataObject>,
    ) -> Result<ITfRange> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

impl ITfContextComposition_Impl for MockContext_Impl {
    fn StartComposition(
        &self,
        _ecwrite: u32,
        pcompositionrange: Ref<'_, ITfRange>,
        psink: Ref<'_, ITfCompositionSink>,
    ) -> Result<ITfComposition> {
        let start_hr = self.document.get()?.borrow().start_composition_hr;
        hr_to_result(start_hr)?;
        let range = pcompositionrange
            .ok()
            .map_err(|_| Error::from_hresult(E_POINTER))?
            .clone();
        let sink = psink.ok().ok().cloned();
        let comp: ITfComposition =
            MockComposition::new(range, sink, Arc::clone(&self.document)).into();
        self.document.get()?.borrow_mut().last_composition = Some(comp.clone());
        Ok(comp)
    }

    fn EnumCompositions(&self) -> Result<IEnumITfCompositionView> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn FindComposition(
        &self,
        _ecread: u32,
        _ptestrange: Ref<'_, ITfRange>,
    ) -> Result<IEnumITfCompositionView> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn TakeOwnership(
        &self,
        _ecwrite: u32,
        _pcomposition: Ref<'_, ITfCompositionView>,
        _psink: Ref<'_, ITfCompositionSink>,
    ) -> Result<ITfComposition> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

#[implement(ITfDocumentMgr, Agile = false)]
pub struct MockDocumentMgr {
    context: StaCell<RefCell<Option<ITfContext>>>,
}

impl MockDocumentMgr {
    pub fn new(context: Option<ITfContext>) -> Self {
        Self {
            context: StaCell::new(RefCell::new(context)),
        }
    }
}

impl ITfDocumentMgr_Impl for MockDocumentMgr_Impl {
    fn CreateContext(
        &self,
        _tidowner: u32,
        _dwflags: u32,
        _punk: Ref<'_, windows_core::IUnknown>,
        _ppic: OutRef<'_, ITfContext>,
        _pectextstore: *mut u32,
    ) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn Push(&self, pic: Ref<'_, ITfContext>) -> Result<()> {
        *self.context.get()?.borrow_mut() = pic.ok().ok().cloned();
        Ok(())
    }

    fn Pop(&self, _dwflags: u32) -> Result<()> {
        *self.context.get()?.borrow_mut() = None;
        Ok(())
    }

    fn GetTop(&self) -> Result<ITfContext> {
        self.context
            .get()?
            .borrow()
            .clone()
            .ok_or_else(|| Error::from_hresult(E_POINTER))
    }

    fn GetBase(&self) -> Result<ITfContext> {
        self.GetTop()
    }

    fn EnumContexts(&self) -> Result<IEnumTfContexts> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

#[implement(
    ITfThreadMgr,
    ITfKeystrokeMgr,
    ITfCompartmentMgr,
    ITfLangBarItemMgr,
    ITfUIElementMgr,
    ITfSource,
    ITfSourceSingle,
    Agile = false
)]
pub struct MockThreadMgr {
    focus: StaCell<RefCell<Option<ITfDocumentMgr>>>,
    keystroke_mgr: StaCell<ComObject<MockKeystrokeMgr>>,
    compartment_mgr: StaCell<ITfCompartmentMgr>,
    langbar_mgr: StaCell<ITfLangBarItemMgr>,
    ui_element_mgr: StaCell<ITfUIElementMgr>,
    next_cookie: StaCell<Cell<u32>>,
    sinks: StaCell<RefCell<HashMap<u32, IUnknown>>>,
    single_sinks: StaCell<RefCell<HashMap<GUID, IUnknown>>>,
}

impl MockThreadMgr {
    pub fn new() -> Self {
        Self::with_focus(None)
    }

    pub fn with_focus(focus: Option<ITfDocumentMgr>) -> Self {
        Self {
            focus: StaCell::new(RefCell::new(focus)),
            keystroke_mgr: StaCell::new(ComObject::new(MockKeystrokeMgr::new())),
            compartment_mgr: StaCell::new(MockCompartmentMgr::new().into()),
            langbar_mgr: StaCell::new(MockLangBarItemMgr::new().into()),
            ui_element_mgr: StaCell::new(MockUIElementMgr::new().into()),
            next_cookie: StaCell::new(Cell::new(1)),
            sinks: StaCell::new(RefCell::new(HashMap::new())),
            single_sinks: StaCell::new(RefCell::new(HashMap::new())),
        }
    }

    pub fn preserved_keys(&self) -> Vec<(GUID, TF_PRESERVEDKEY)> {
        self.keystroke_mgr
            .get()
            .ok()
            .and_then(|km| km.preserved_keys.get().ok().map(|p| p.borrow().clone()))
            .unwrap_or_default()
    }
}

impl ITfThreadMgr_Impl for MockThreadMgr_Impl {
    fn Activate(&self) -> Result<u32> {
        Ok(1)
    }

    fn Deactivate(&self) -> Result<()> {
        Ok(())
    }

    fn CreateDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn EnumDocumentMgrs(&self) -> Result<IEnumTfDocumentMgrs> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetFocus(&self) -> Result<ITfDocumentMgr> {
        self.focus
            .get()?
            .borrow()
            .clone()
            .ok_or_else(|| Error::from_hresult(E_POINTER))
    }

    fn SetFocus(&self, pdimfocus: Ref<'_, ITfDocumentMgr>) -> Result<()> {
        *self.focus.get()?.borrow_mut() = pdimfocus.ok().ok().cloned();
        Ok(())
    }

    fn AssociateFocus(
        &self,
        _hwnd: HWND,
        _pdimnew: Ref<'_, ITfDocumentMgr>,
    ) -> Result<ITfDocumentMgr> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn IsThreadFocus(&self) -> Result<BOOL> {
        Ok(true.into())
    }

    fn GetFunctionProvider(&self, _clsid: *const GUID) -> Result<ITfFunctionProvider> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn EnumFunctionProviders(&self) -> Result<IEnumTfFunctionProviders> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetGlobalCompartment(&self) -> Result<ITfCompartmentMgr> {
        Ok(self.compartment_mgr.get()?.clone())
    }
}

impl ITfKeystrokeMgr_Impl for MockThreadMgr_Impl {
    fn AdviseKeyEventSink(
        &self,
        tid: u32,
        psink: Ref<'_, ITfKeyEventSink>,
        fforeground: BOOL,
    ) -> Result<()> {
        let km: ITfKeystrokeMgr = self.keystroke_mgr.get()?.to_interface();
        unsafe { km.AdviseKeyEventSink(tid, psink.as_ref(), fforeground.as_bool()) }
    }

    fn UnadviseKeyEventSink(&self, tid: u32) -> Result<()> {
        let km: ITfKeystrokeMgr = self.keystroke_mgr.get()?.to_interface();
        unsafe { km.UnadviseKeyEventSink(tid) }
    }

    fn GetForeground(&self) -> Result<GUID> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn TestKeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn TestKeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn KeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn KeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn GetPreservedKey(
        &self,
        _pic: Ref<'_, ITfContext>,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> Result<GUID> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn IsPreservedKey(&self, _rguid: *const GUID, _pprekey: *const TF_PRESERVEDKEY) -> Result<BOOL> {
        Ok(false.into())
    }

    fn PreserveKey(
        &self,
        tid: u32,
        rguid: *const GUID,
        prekey: *const TF_PRESERVEDKEY,
        pchdesc: &PCWSTR,
        cchdesc: u32,
    ) -> Result<()> {
        let km: ITfKeystrokeMgr = self.keystroke_mgr.get()?.to_interface();
        let slice = if pchdesc.is_null() || cchdesc == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(pchdesc.0, cchdesc as usize) }
        };
        unsafe { km.PreserveKey(tid, rguid, prekey, slice) }
    }

    fn UnpreserveKey(&self, rguid: *const GUID, pprekey: *const TF_PRESERVEDKEY) -> Result<()> {
        let km: ITfKeystrokeMgr = self.keystroke_mgr.get()?.to_interface();
        unsafe { km.UnpreserveKey(rguid, pprekey) }
    }

    fn SetPreservedKeyDescription(
        &self,
        _rguid: *const GUID,
        _pchdesc: &PCWSTR,
        _cchdesc: u32,
    ) -> Result<()> {
        Ok(())
    }

    fn GetPreservedKeyDescription(&self, _rguid: *const GUID) -> Result<BSTR> {
        Ok(BSTR::new())
    }

    fn SimulatePreservedKey(
        &self,
        _pic: Ref<'_, ITfContext>,
        _rguid: *const GUID,
    ) -> Result<BOOL> {
        Ok(false.into())
    }
}

impl ITfCompartmentMgr_Impl for MockThreadMgr_Impl {
    fn GetCompartment(&self, rguid: *const GUID) -> Result<ITfCompartment> {
        unsafe { self.compartment_mgr.get()?.GetCompartment(rguid) }
    }

    fn ClearCompartment(&self, tid: u32, rguid: *const GUID) -> Result<()> {
        unsafe { self.compartment_mgr.get()?.ClearCompartment(tid, rguid) }
    }

    fn EnumCompartments(&self) -> Result<IEnumGUID> {
        unsafe { self.compartment_mgr.get()?.EnumCompartments() }
    }
}

impl ITfLangBarItemMgr_Impl for MockThreadMgr_Impl {
    fn EnumItems(&self) -> Result<IEnumTfLangBarItems> {
        unsafe { self.langbar_mgr.get()?.EnumItems() }
    }

    fn GetItem(&self, rguid: *const GUID) -> Result<ITfLangBarItem> {
        unsafe { self.langbar_mgr.get()?.GetItem(rguid) }
    }

    fn AddItem(&self, punk: Ref<'_, ITfLangBarItem>) -> Result<()> {
        unsafe { self.langbar_mgr.get()?.AddItem(punk.as_ref()) }
    }

    fn RemoveItem(&self, punk: Ref<'_, ITfLangBarItem>) -> Result<()> {
        unsafe { self.langbar_mgr.get()?.RemoveItem(punk.as_ref()) }
    }

    fn AdviseItemSink(
        &self,
        punk: Ref<'_, ITfLangBarItemSink>,
        pdwcookie: *mut u32,
        rguiditem: *const GUID,
    ) -> Result<()> {
        if !pdwcookie.is_null() {
            unsafe { *pdwcookie = 1 };
        }
        let _ = (punk, rguiditem);
        Ok(())
    }

    fn UnadviseItemSink(&self, _dwcookie: u32) -> Result<()> {
        Ok(())
    }

    fn GetItemFloatingRect(&self, _dwthreadid: u32, _rguid: *const GUID) -> Result<RECT> {
        Ok(RECT::default())
    }

    fn GetItemsStatus(
        &self,
        _ulcount: u32,
        _prgguid: *const GUID,
        _pdwstatus: *mut u32,
    ) -> Result<()> {
        Ok(())
    }

    fn GetItemNum(&self) -> Result<u32> {
        unsafe { self.langbar_mgr.get()?.GetItemNum() }
    }

    fn GetItems(
        &self,
        _ulcount: u32,
        _ppitem: OutRef<'_, ITfLangBarItem>,
        _pinfo: *mut TF_LANGBARITEMINFO,
        _pdwstatus: *mut u32,
        pcfetched: *mut u32,
    ) -> Result<()> {
        if !pcfetched.is_null() {
            unsafe { *pcfetched = 0 };
        }
        Ok(())
    }

    fn AdviseItemsSink(
        &self,
        _ulcount: u32,
        _ppunk: *const Option<ITfLangBarItemSink>,
        _pguiditem: *const GUID,
        _pdwcookie: *mut u32,
    ) -> Result<()> {
        Ok(())
    }

    fn UnadviseItemsSink(&self, _ulcount: u32, _pdwcookie: *const u32) -> Result<()> {
        Ok(())
    }
}

impl ITfUIElementMgr_Impl for MockThreadMgr_Impl {
    fn BeginUIElement(
        &self,
        pelement: Ref<'_, ITfUIElement>,
        pbshow: *mut BOOL,
        pdwuielementid: *mut u32,
    ) -> Result<()> {
        unsafe {
            self.ui_element_mgr
                .get()?
                .BeginUIElement(pelement.as_ref(), pbshow, pdwuielementid)
        }
    }

    fn UpdateUIElement(&self, dwuielementid: u32) -> Result<()> {
        unsafe { self.ui_element_mgr.get()?.UpdateUIElement(dwuielementid) }
    }

    fn EndUIElement(&self, dwuielementid: u32) -> Result<()> {
        unsafe { self.ui_element_mgr.get()?.EndUIElement(dwuielementid) }
    }

    fn GetUIElement(&self, dwuielementid: u32) -> Result<ITfUIElement> {
        unsafe { self.ui_element_mgr.get()?.GetUIElement(dwuielementid) }
    }

    fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
        unsafe { self.ui_element_mgr.get()?.EnumUIElements() }
    }
}

impl ITfSource_Impl for MockThreadMgr_Impl {
    fn AdviseSink(&self, _riid: *const GUID, punk: Ref<'_, IUnknown>) -> Result<u32> {
        let unk = punk.ok().map_err(|_| Error::from_hresult(E_INVALIDARG))?;
        let c = self.next_cookie.get()?;
        let cookie = c.get();
        c.set(cookie + 1);
        self.sinks.get()?.borrow_mut().insert(cookie, unk.clone());
        Ok(cookie)
    }

    fn UnadviseSink(&self, dwcookie: u32) -> Result<()> {
        self.sinks.get()?.borrow_mut().remove(&dwcookie);
        Ok(())
    }
}

impl ITfSourceSingle_Impl for MockThreadMgr_Impl {
    fn AdviseSingleSink(
        &self,
        _tid: u32,
        riid: *const GUID,
        punk: Ref<'_, IUnknown>,
    ) -> Result<()> {
        if riid.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        let unk = punk.ok().map_err(|_| Error::from_hresult(E_INVALIDARG))?;
        self.single_sinks
            .get()?
            .borrow_mut()
            .insert(unsafe { *riid }, unk.clone());
        Ok(())
    }

    fn UnadviseSingleSink(&self, _tid: u32, riid: *const GUID) -> Result<()> {
        if !riid.is_null() {
            self.single_sinks
                .get()?
                .borrow_mut()
                .remove(unsafe { &*riid });
        }
        Ok(())
    }
}

#[implement(ITfKeystrokeMgr, Agile = false)]
pub struct MockKeystrokeMgr {
    sink: StaCell<RefCell<Option<ITfKeyEventSink>>>,
    pub(crate) preserved_keys: StaCell<RefCell<Vec<(GUID, TF_PRESERVEDKEY)>>>,
}

impl MockKeystrokeMgr {
    pub fn new() -> Self {
        Self {
            sink: StaCell::new(RefCell::new(None)),
            preserved_keys: StaCell::new(RefCell::new(Vec::new())),
        }
    }
}

impl ITfKeystrokeMgr_Impl for MockKeystrokeMgr_Impl {
    fn AdviseKeyEventSink(
        &self,
        _tid: u32,
        psink: Ref<'_, ITfKeyEventSink>,
        _fforeground: BOOL,
    ) -> Result<()> {
        *self.sink.get()?.borrow_mut() = psink.ok().ok().cloned();
        Ok(())
    }

    fn UnadviseKeyEventSink(&self, _tid: u32) -> Result<()> {
        *self.sink.get()?.borrow_mut() = None;
        Ok(())
    }

    fn GetForeground(&self) -> Result<GUID> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn TestKeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn TestKeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn KeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn KeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn GetPreservedKey(
        &self,
        _pic: Ref<'_, ITfContext>,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> Result<GUID> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn IsPreservedKey(&self, _rguid: *const GUID, _pprekey: *const TF_PRESERVEDKEY) -> Result<BOOL> {
        Ok(false.into())
    }

    fn PreserveKey(
        &self,
        _tid: u32,
        rguid: *const GUID,
        prekey: *const TF_PRESERVEDKEY,
        _pchdesc: &PCWSTR,
        _cchdesc: u32,
    ) -> Result<()> {
        if !rguid.is_null() && !prekey.is_null() {
            unsafe {
                self.preserved_keys
                    .get()?
                    .borrow_mut()
                    .push((*rguid, *prekey));
            }
        }
        Ok(())
    }

    fn UnpreserveKey(&self, rguid: *const GUID, _pprekey: *const TF_PRESERVEDKEY) -> Result<()> {
        if !rguid.is_null() {
            let target = unsafe { *rguid };
            self.preserved_keys
                .get()?
                .borrow_mut()
                .retain(|(guid, _)| *guid != target);
        }
        Ok(())
    }

    fn SetPreservedKeyDescription(
        &self,
        _rguid: *const GUID,
        _pchdesc: &PCWSTR,
        _cchdesc: u32,
    ) -> Result<()> {
        Ok(())
    }

    fn GetPreservedKeyDescription(&self, _rguid: *const GUID) -> Result<BSTR> {
        Ok(BSTR::new())
    }

    fn SimulatePreservedKey(
        &self,
        _pic: Ref<'_, ITfContext>,
        _rguid: *const GUID,
    ) -> Result<BOOL> {
        Ok(false.into())
    }
}

#[implement(ITfCompartment, ITfSource, Agile = false)]
pub struct MockCompartment {
    guid: GUID,
    value: StaCell<Cell<i32>>,
    next_cookie: StaCell<Cell<u32>>,
    sinks: StaCell<RefCell<Vec<(u32, ITfCompartmentEventSink)>>>,
}

impl MockCompartment {
    pub fn new(guid: GUID) -> Self {
        Self {
            guid,
            value: StaCell::new(Cell::new(0)),
            next_cookie: StaCell::new(Cell::new(1)),
            sinks: StaCell::new(RefCell::new(Vec::new())),
        }
    }
}

impl ITfCompartment_Impl for MockCompartment_Impl {
    fn SetValue(&self, _tid: u32, pvarvalue: *const VARIANT) -> Result<()> {
        let lval = read_variant_i4(pvarvalue)?;
        self.value.get()?.set(lval);
        // Synchronously fire reentrant `OnChange` callbacks just like Windows TSF.
        let targets: Vec<ITfCompartmentEventSink> = self
            .sinks
            .get()?
            .borrow()
            .iter()
            .map(|(_, s)| s.clone())
            .collect();
        for sink in targets {
            let _ = unsafe { sink.OnChange(&self.guid) };
        }
        Ok(())
    }

    fn GetValue(&self) -> Result<VARIANT> {
        Ok(VARIANT::from(self.value.get()?.get()))
    }
}

impl ITfSource_Impl for MockCompartment_Impl {
    fn AdviseSink(&self, riid: *const GUID, punk: Ref<'_, IUnknown>) -> Result<u32> {
        if riid.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        let unk = punk.ok().map_err(|_| Error::from_hresult(E_INVALIDARG))?;
        let sink: ITfCompartmentEventSink = unk.cast()?;
        let c = self.next_cookie.get()?;
        let cookie = c.get();
        c.set(cookie + 1);
        self.sinks.get()?.borrow_mut().push((cookie, sink));
        Ok(cookie)
    }

    fn UnadviseSink(&self, dwcookie: u32) -> Result<()> {
        self.sinks
            .get()?
            .borrow_mut()
            .retain(|(ck, _)| *ck != dwcookie);
        Ok(())
    }
}

#[implement(ITfCompartmentMgr, Agile = false)]
pub struct MockCompartmentMgr {
    compartments: StaCell<RefCell<HashMap<GUID, ITfCompartment>>>,
}

impl MockCompartmentMgr {
    pub fn new() -> Self {
        Self {
            compartments: StaCell::new(RefCell::new(HashMap::new())),
        }
    }
}

impl ITfCompartmentMgr_Impl for MockCompartmentMgr_Impl {
    fn GetCompartment(&self, rguid: *const GUID) -> Result<ITfCompartment> {
        if rguid.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        let key = unsafe { *rguid };
        let cell = self.compartments.get()?;
        let mut map = cell.borrow_mut();
        let comp = map
            .entry(key)
            .or_insert_with(|| MockCompartment::new(key).into());
        Ok(comp.clone())
    }

    fn ClearCompartment(&self, _tid: u32, rguid: *const GUID) -> Result<()> {
        if !rguid.is_null() {
            let key = unsafe { *rguid };
            self.compartments.get()?.borrow_mut().remove(&key);
        }
        Ok(())
    }

    fn EnumCompartments(&self) -> Result<IEnumGUID> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

#[implement(ITfLangBarItemMgr, Agile = false)]
pub struct MockLangBarItemMgr {
    items: StaCell<RefCell<Vec<ITfLangBarItem>>>,
}

impl MockLangBarItemMgr {
    pub fn new() -> Self {
        Self {
            items: StaCell::new(RefCell::new(Vec::new())),
        }
    }
}

impl ITfLangBarItemMgr_Impl for MockLangBarItemMgr_Impl {
    fn EnumItems(&self) -> Result<IEnumTfLangBarItems> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn GetItem(&self, _rguid: *const GUID) -> Result<ITfLangBarItem> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn AddItem(&self, punk: Ref<'_, ITfLangBarItem>) -> Result<()> {
        if let Ok(item) = punk.ok() {
            self.items.get()?.borrow_mut().push(item.clone());
        }
        Ok(())
    }

    fn RemoveItem(&self, punk: Ref<'_, ITfLangBarItem>) -> Result<()> {
        if let Ok(item) = punk.ok() {
            self.items
                .get()?
                .borrow_mut()
                .retain(|existing| existing != item);
        }
        Ok(())
    }

    fn AdviseItemSink(
        &self,
        _punk: Ref<'_, ITfLangBarItemSink>,
        pdwcookie: *mut u32,
        _rguiditem: *const GUID,
    ) -> Result<()> {
        if !pdwcookie.is_null() {
            unsafe { *pdwcookie = 1 };
        }
        Ok(())
    }

    fn UnadviseItemSink(&self, _dwcookie: u32) -> Result<()> {
        Ok(())
    }

    fn GetItemFloatingRect(&self, _dwthreadid: u32, _rguid: *const GUID) -> Result<RECT> {
        Ok(RECT::default())
    }

    fn GetItemsStatus(
        &self,
        _ulcount: u32,
        _prgguid: *const GUID,
        _pdwstatus: *mut u32,
    ) -> Result<()> {
        Ok(())
    }

    fn GetItemNum(&self) -> Result<u32> {
        Ok(self.items.get()?.borrow().len() as u32)
    }

    fn GetItems(
        &self,
        _ulcount: u32,
        _ppitem: OutRef<'_, ITfLangBarItem>,
        _pinfo: *mut TF_LANGBARITEMINFO,
        _pdwstatus: *mut u32,
        pcfetched: *mut u32,
    ) -> Result<()> {
        if !pcfetched.is_null() {
            unsafe { *pcfetched = 0 };
        }
        Ok(())
    }

    fn AdviseItemsSink(
        &self,
        _ulcount: u32,
        _ppunk: *const Option<ITfLangBarItemSink>,
        _pguiditem: *const GUID,
        _pdwcookie: *mut u32,
    ) -> Result<()> {
        Ok(())
    }

    fn UnadviseItemsSink(&self, _ulcount: u32, _pdwcookie: *const u32) -> Result<()> {
        Ok(())
    }
}

#[implement(ITfUIElementMgr, Agile = false)]
pub struct MockUIElementMgr {
    next_id: StaCell<Cell<u32>>,
    elements: StaCell<RefCell<HashMap<u32, ITfUIElement>>>,
}

impl MockUIElementMgr {
    pub fn new() -> Self {
        Self {
            next_id: StaCell::new(Cell::new(1)),
            elements: StaCell::new(RefCell::new(HashMap::new())),
        }
    }
}

impl ITfUIElementMgr_Impl for MockUIElementMgr_Impl {
    fn BeginUIElement(
        &self,
        pelement: Ref<'_, ITfUIElement>,
        pbshow: *mut BOOL,
        pdwuielementid: *mut u32,
    ) -> Result<()> {
        let id_cell = self.next_id.get()?;
        let id = id_cell.get();
        id_cell.set(id + 1);
        if let Ok(elem) = pelement.ok() {
            self.elements.get()?.borrow_mut().insert(id, elem.clone());
        }
        if !pbshow.is_null() {
            unsafe { *pbshow = true.into() };
        }
        if !pdwuielementid.is_null() {
            unsafe { *pdwuielementid = id };
        }
        Ok(())
    }

    fn UpdateUIElement(&self, _dwuielementid: u32) -> Result<()> {
        Ok(())
    }

    fn EndUIElement(&self, dwuielementid: u32) -> Result<()> {
        self.elements.get()?.borrow_mut().remove(&dwuielementid);
        Ok(())
    }

    fn GetUIElement(&self, dwuielementid: u32) -> Result<ITfUIElement> {
        self.elements
            .get()?
            .borrow()
            .get(&dwuielementid)
            .cloned()
            .ok_or_else(|| Error::from_hresult(E_INVALIDARG))
    }

    fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

type TerminationCallback = Box<dyn Fn(u32, Option<&ITfComposition>)>;

#[implement(ITfCompositionSink, Agile = false)]
pub struct MockCompositionSink {
    handler: StaCell<RefCell<Option<TerminationCallback>>>,
    pub unexpected_terminations: StaCell<Cell<u32>>,
}

impl MockCompositionSink {
    pub fn new() -> Self {
        Self {
            handler: StaCell::new(RefCell::new(None)),
            unexpected_terminations: StaCell::new(Cell::new(0)),
        }
    }

    pub fn set_handler(&self, handler: impl Fn(u32, Option<&ITfComposition>) + 'static) {
        if let Ok(cell) = self.handler.get() {
            *cell.borrow_mut() = Some(Box::new(handler));
        }
    }
}

impl ITfCompositionSink_Impl for MockCompositionSink_Impl {
    fn OnCompositionTerminated(
        &self,
        ecwrite: u32,
        pcomposition: Ref<'_, ITfComposition>,
    ) -> Result<()> {
        let comp = pcomposition.ok().ok();
        if let Some(cb) = self.handler.get()?.borrow().as_ref() {
            cb(ecwrite, comp);
        }
        Ok(())
    }
}
