#pragma once

#include <Windows.h>
#include <msctf.h>

namespace llm_ime {

// Reads the composition/caret rectangle through a synchronous read-only edit
// session. The host can report success while returning a rectangle that does
// not describe the range, so `usable` reports whether the rectangle is fit to
// position the candidate window. Callers must fall back when it is false.
HRESULT GetCandidateCaretRect(ITfContext* context, ITfComposition* composition,
                              ITfContextView* view, TfClientId client_id,
                              RECT* caret_rect, bool* usable = nullptr);

}  // namespace llm_ime
