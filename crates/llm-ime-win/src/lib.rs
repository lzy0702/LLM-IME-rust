#![cfg(windows)]

pub mod com;
pub mod dll_state;
pub mod ffi_guard;
pub mod ipc;
pub mod sta_cell;
pub mod tsf;
pub mod ui;

pub use com::class_factory::{dll_can_unload_now, dll_get_class_object, ClassFactory};
pub use com::registration::{dll_register_server, dll_unregister_server};
pub use dll_state::{dll_instance, module_ref_count, set_dll_instance, ModuleRefGuard};
pub use ipc::{
    BackendWorker, OverlappedReadOp, OverlappedWriteOp, WorkerEvent, WorkerMetrics,
    WM_BACKEND_RESULT,
};
pub use sta_cell::StaCell;
pub use tsf::display_attribute::{DisplayAttributeEnum, DisplayAttributeInfo};
pub use tsf::guids::{
    tsf_categories, GUID_CANDIDATE_UI_ELEMENT, GUID_DISPLAY_ATTRIBUTE, GUID_FUNCTION_PROVIDER,
    GUID_IME_MODE_PRESERVED_KEY, GUID_PROFILE, GUID_TEXT_SERVICE_CLSID, LANGID_ZH_CN,
    PROFILE_DISPLAY_NAME_RESOURCE_ID, PROFILE_ICON_INDEX, PROFILE_TIP, TEXT_SERVICE_DESCRIPTION,
};
pub use ui::{resolve_caret_rect, CandidateWindow, CaretEditSession};
