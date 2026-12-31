use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub mod native_lim2;
pub mod overlapped;
pub mod worker;

pub const WM_BACKEND_RESULT: u32 = WM_APP + 41;

pub use overlapped::{OverlappedReadOp, OverlappedWriteOp, OwnedEvent, OwnedHandle};
pub use worker::{BackendWorker, WorkerEvent, WorkerMetrics};
