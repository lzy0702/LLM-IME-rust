#include "llm_ime/candidate_ui_element.h"

#include <OleAuto.h>

#include <algorithm>

namespace llm_ime {

CandidateUIElement::CandidateUIElement(CandidateUIElementCallbacks callbacks)
    : callbacks_(std::move(callbacks)) {
  ModuleAddRef();
}

CandidateUIElement::~CandidateUIElement() {
  ModuleRelease();
}

void CandidateUIElement::SetContent(const CandidateWindowContent& content) {
  content_ = content;
}

STDMETHODIMP CandidateUIElement::QueryInterface(REFIID riid, void** object) {
  if (object == nullptr) return E_POINTER;
  *object = nullptr;
  if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfUIElement) ||
      IsEqualIID(riid, IID_ITfCandidateListUIElement) ||
      IsEqualIID(riid, IID_ITfCandidateListUIElementBehavior)) {
    *object = static_cast<ITfCandidateListUIElementBehavior*>(this);
  } else if (IsEqualIID(riid, IID_ITfIntegratableCandidateListUIElement)) {
    *object = static_cast<ITfIntegratableCandidateListUIElement*>(this);
  } else {
    return E_NOINTERFACE;
  }
  AddRef();
  return S_OK;
}

STDMETHODIMP_(ULONG) CandidateUIElement::AddRef() {
  return static_cast<ULONG>(InterlockedIncrement(&ref_count_));
}

STDMETHODIMP_(ULONG) CandidateUIElement::Release() {
  const LONG count = InterlockedDecrement(&ref_count_);
  if (count == 0) delete this;
  return static_cast<ULONG>(count);
}

STDMETHODIMP CandidateUIElement::GetDescription(BSTR* description) {
  if (description == nullptr) return E_POINTER;
  *description = SysAllocString(L"LLM IME candidate list");
  return *description == nullptr ? E_OUTOFMEMORY : S_OK;
}

STDMETHODIMP CandidateUIElement::GetGUID(GUID* guid) {
  if (guid == nullptr) return E_POINTER;
  *guid = kCandidateUIElementGuid;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::Show(BOOL show) {
  shown_ = show != FALSE;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::IsShown(BOOL* shown) {
  if (shown == nullptr) return E_POINTER;
  *shown = shown_ ? TRUE : FALSE;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::GetUpdatedFlags(DWORD* flags) {
  if (flags == nullptr) return E_POINTER;
  *flags = TF_CLUIE_DOCUMENTMGR | TF_CLUIE_COUNT | TF_CLUIE_SELECTION |
           TF_CLUIE_STRING | TF_CLUIE_PAGEINDEX | TF_CLUIE_CURRENTPAGE;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::GetDocumentMgr(ITfDocumentMgr** document_mgr) {
  if (document_mgr == nullptr) return E_POINTER;
  *document_mgr = nullptr;
  if (callbacks_.document_mgr == nullptr) return E_NOTIMPL;
  *document_mgr = callbacks_.document_mgr();
  return *document_mgr == nullptr ? E_FAIL : S_OK;
}

STDMETHODIMP CandidateUIElement::GetCount(UINT* count) {
  if (count == nullptr) return E_POINTER;
  *count = static_cast<UINT>(content_.total_count);
  return S_OK;
}

STDMETHODIMP CandidateUIElement::GetSelection(UINT* index) {
  if (index == nullptr) return E_POINTER;
  *index = static_cast<UINT>(content_.selected_index);
  return S_OK;
}

STDMETHODIMP CandidateUIElement::GetString(UINT index, BSTR* text) {
  if (text == nullptr) return E_POINTER;
  *text = nullptr;
  for (const CandidateWindowItem& item : content_.items) {
    if (item.candidate_index == index) {
      *text = SysAllocString(item.word.c_str());
      return *text == nullptr ? E_OUTOFMEMORY : S_OK;
    }
  }
  return E_INVALIDARG;
}

STDMETHODIMP CandidateUIElement::GetPageIndex(UINT* indices, UINT size,
                                              UINT* page_count) {
  if (page_count == nullptr) return E_POINTER;
  const UINT pages = static_cast<UINT>(content_.page_count);
  if (indices == nullptr || size == 0) {
    *page_count = pages;
    return S_OK;
  }
  if (size < pages) {
    *page_count = pages;
    return HRESULT_FROM_WIN32(ERROR_MORE_DATA);
  }
  for (UINT page = 0; page < pages; ++page) {
    indices[page] = static_cast<UINT>(page * content_.page_size);
  }
  *page_count = pages;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::SetPageIndex(UINT* indices, UINT page_count) {
  if (indices == nullptr || page_count == 0) return E_INVALIDARG;
  const UINT current_start = static_cast<UINT>(content_.page_index * content_.page_size);
  bool found = false;
  for (UINT index = 0; index < page_count; ++index) {
    if (indices[index] == current_start) {
      found = true;
      break;
    }
  }
  if (!found || callbacks_.set_page_start == nullptr) return E_INVALIDARG;
  callbacks_.set_page_start(current_start);
  return S_OK;
}

STDMETHODIMP CandidateUIElement::GetCurrentPage(UINT* page) {
  if (page == nullptr) return E_POINTER;
  *page = static_cast<UINT>(content_.page_index);
  return S_OK;
}

STDMETHODIMP CandidateUIElement::SetSelection(UINT index) {
  if (index >= content_.total_count) return E_INVALIDARG;
  content_.selected_index = index;
  if (callbacks_.highlight != nullptr) callbacks_.highlight(index);
  return S_OK;
}

STDMETHODIMP CandidateUIElement::Finalize() {
  if (content_.total_count == 0) return E_UNEXPECTED;
  if (callbacks_.select != nullptr) callbacks_.select(content_.selected_index);
  return S_OK;
}

STDMETHODIMP CandidateUIElement::Abort() {
  if (callbacks_.abort != nullptr) callbacks_.abort();
  return S_OK;
}

STDMETHODIMP CandidateUIElement::SetIntegrationStyle(GUID style) {
  integration_style_ = style;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::GetSelectionStyle(
    TfIntegratableCandidateListSelectionStyle* style) {
  if (style == nullptr) return E_POINTER;
  *style = STYLE_ACTIVE_SELECTION;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::OnKeyDown(WPARAM wparam, LPARAM,
                                           BOOL* eaten) {
  if (eaten == nullptr) return E_POINTER;
  *eaten = TRUE;
  if (wparam == VK_UP && content_.selected_index > 0) {
    return SetSelection(static_cast<UINT>(content_.selected_index - 1));
  }
  if (wparam == VK_DOWN && content_.selected_index + 1 < content_.total_count) {
    return SetSelection(static_cast<UINT>(content_.selected_index + 1));
  }
  if ((wparam == VK_LEFT || wparam == VK_RIGHT) && callbacks_.set_page_start != nullptr) {
    const std::size_t page = content_.page_index;
    if (wparam == VK_LEFT && page > 0) {
      callbacks_.set_page_start((page - 1) * content_.page_size);
    } else if (wparam == VK_RIGHT && page + 1 < content_.page_count) {
      callbacks_.set_page_start((page + 1) * content_.page_size);
    }
    return S_OK;
  }
  if (wparam >= '1' && wparam <= '9') {
    const std::size_t offset = static_cast<std::size_t>(wparam - '1');
    if (offset < content_.items.size()) {
      if (callbacks_.select != nullptr) {
        callbacks_.select(content_.items[offset].candidate_index);
      }
    }
    return S_OK;
  }
  if (wparam == VK_RETURN) return Finalize();
  if (wparam == VK_ESCAPE) return Abort();
  *eaten = FALSE;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::ShowCandidateNumbers(BOOL* show) {
  if (show == nullptr) return E_POINTER;
  *show = TRUE;
  return S_OK;
}

STDMETHODIMP CandidateUIElement::FinalizeExactCompositionString() {
  if (callbacks_.finalize_raw != nullptr) callbacks_.finalize_raw();
  return S_OK;
}

}  // namespace llm_ime
