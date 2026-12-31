#include "llm_ime/candidate_accessibility.h"

#include <OleAuto.h>

#include <algorithm>

#include "llm_ime/globals.h"

namespace llm_ime {
namespace {

void InitVariant(VARIANT* value) {
  if (value != nullptr) VariantInit(value);
}

void StringVariant(VARIANT* value, const std::wstring& text) {
  InitVariant(value);
  value->vt = VT_BSTR;
  value->bstrVal = SysAllocString(text.c_str());
}

void BoolVariant(VARIANT* value, bool flag) {
  InitVariant(value);
  value->vt = VT_BOOL;
  value->boolVal = flag ? VARIANT_TRUE : VARIANT_FALSE;
}

void IntVariant(VARIANT* value, int number) {
  InitVariant(value);
  value->vt = VT_I4;
  value->lVal = number;
}

SAFEARRAY* RuntimeId(int id) {
  SAFEARRAY* result = SafeArrayCreateVector(VT_I4, 0, 2);
  if (result == nullptr) return nullptr;
  LONG index = 0;
  int prefix = UiaAppendRuntimeId;
  SafeArrayPutElement(result, &index, &prefix);
  index = 1;
  SafeArrayPutElement(result, &index, &id);
  return result;
}

SAFEARRAY* EmptyProviderArray() {
  return SafeArrayCreateVector(VT_UNKNOWN, 0, 0);
}

void DefaultOptions(ProviderOptions* options) {
  if (options != nullptr) *options = ProviderOptions_ClientSideProvider;
}

std::wstring RootName(const CandidateWindowContent& content) {
  if (content.status == CandidateWindowStatus::Loading) {
    return L"LLM IME 正在获取候选";
  }
  if (content.status == CandidateWindowStatus::Offline) {
    return L"LLM IME 后端离线，Enter 上屏拼音";
  }
  std::wstring name = L"LLM IME 候选，共 " + std::to_wstring(content.total_count) + L" 项";
  for (const CandidateWindowItem& item : content.items) {
    if (item.candidate_index == content.selected_index) {
      name += L"，当前 " + std::to_wstring(item.number) + L". " + item.word;
      break;
    }
  }
  return name;
}

}  // namespace

class CandidateAccessibleItem final : public IRawElementProviderSimple,
                                      public IRawElementProviderFragment,
                                      public ISelectionItemProvider {
 public:
  CandidateAccessibleItem(CandidateAccessibilityRoot* root,
                          CandidateWindowItem item, std::size_t position)
      : root_(root), item_(std::move(item)), position_(position) {
    ModuleAddRef();
  }
  virtual ~CandidateAccessibleItem() { ModuleRelease(); }

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_IRawElementProviderSimple)) {
      *object = static_cast<IRawElementProviderSimple*>(this);
    } else if (IsEqualIID(riid, IID_IRawElementProviderFragment)) {
      *object = static_cast<IRawElementProviderFragment*>(this);
    } else if (IsEqualIID(riid, IID_ISelectionItemProvider)) {
      *object = static_cast<ISelectionItemProvider*>(this);
    } else {
      return E_NOINTERFACE;
    }
    AddRef();
    return S_OK;
  }
  STDMETHOD_(ULONG, AddRef)() override {
    return static_cast<ULONG>(InterlockedIncrement(&ref_count_));
  }
  STDMETHOD_(ULONG, Release)() override {
    const LONG count = InterlockedDecrement(&ref_count_);
    if (count == 0) delete this;
    return static_cast<ULONG>(count);
  }
  STDMETHOD(get_ProviderOptions)(ProviderOptions* options) override {
    DefaultOptions(options);
    return S_OK;
  }
  STDMETHOD(GetPatternProvider)(PATTERNID pattern, IUnknown** provider) override {
    if (provider == nullptr) return E_POINTER;
    *provider = nullptr;
    if (pattern == UIA_SelectionItemPatternId) {
      *provider = static_cast<ISelectionItemProvider*>(this);
      AddRef();
    }
    return S_OK;
  }
  STDMETHOD(GetPropertyValue)(PROPERTYID property, VARIANT* value) override {
    if (value == nullptr) return E_POINTER;
    switch (property) {
      case UIA_NamePropertyId:
        StringVariant(value, std::to_wstring(item_.number) + L". " + item_.word);
        break;
      case UIA_AutomationIdPropertyId:
        StringVariant(value, L"IME_Candidate_Item_" + std::to_wstring(item_.candidate_index));
        break;
      case UIA_ControlTypePropertyId:
        IntVariant(value, UIA_ListItemControlTypeId);
        break;
      case UIA_LocalizedControlTypePropertyId:
        StringVariant(value, L"候选");
        break;
      case UIA_IsOffscreenPropertyId: {
        bool offscreen = !IsWindowVisible(root_->hwnd_);
        if (position_ < root_->layout_.items.size() && root_->viewport_height_ > 0.0f) {
          const auto& bounds = root_->layout_.items[position_].bounds;
          offscreen = offscreen || bounds.bottom <= root_->scroll_offset_ ||
                      bounds.top >= root_->scroll_offset_ + root_->viewport_height_;
        }
        BoolVariant(value, offscreen);
        break;
      }
      case UIA_HasKeyboardFocusPropertyId:
      case UIA_IsKeyboardFocusablePropertyId:
        BoolVariant(value, false);
        break;
      case UIA_IsEnabledPropertyId:
      case UIA_IsControlElementPropertyId:
      case UIA_IsContentElementPropertyId:
        BoolVariant(value, true);
        break;
      case UIA_SelectionItemIsSelectedPropertyId:
        BoolVariant(value, item_.candidate_index == root_->content_.selected_index);
        break;
      default:
        InitVariant(value);
        break;
    }
    return S_OK;
  }
  STDMETHOD(get_HostRawElementProvider)(IRawElementProviderSimple** provider) override {
    if (provider == nullptr) return E_POINTER;
    *provider = nullptr;
    return S_OK;
  }
  STDMETHOD(Navigate)(NavigateDirection direction,
                      IRawElementProviderFragment** fragment) override {
    if (fragment == nullptr) return E_POINTER;
    *fragment = nullptr;
    if (direction == NavigateDirection_Parent) {
      *fragment = root_;
      (*fragment)->AddRef();
    } else if (direction == NavigateDirection_NextSibling &&
               position_ + 1 < root_->items_.size()) {
      *fragment = root_->ItemAt(position_ + 1).Detach();
    } else if (direction == NavigateDirection_PreviousSibling && position_ > 0) {
      *fragment = root_->ItemAt(position_ - 1).Detach();
    }
    return S_OK;
  }
  STDMETHOD(GetRuntimeId)(SAFEARRAY** runtime_id) override {
    if (runtime_id == nullptr) return E_POINTER;
    *runtime_id = RuntimeId(static_cast<int>(item_.candidate_index + 1));
    return *runtime_id == nullptr ? E_OUTOFMEMORY : S_OK;
  }
  STDMETHOD(get_BoundingRectangle)(UiaRect* rectangle) override {
    if (rectangle == nullptr) return E_POINTER;
    if (position_ >= root_->layout_.items.size()) return E_FAIL;
    const auto& bounds = root_->layout_.items[position_].bounds;
    const float scale = static_cast<float>(root_->dpi_) / 96.0f;
    POINT origin = {};
    if (root_->hwnd_ != nullptr) ClientToScreen(root_->hwnd_, &origin);
    *rectangle = {origin.x + bounds.left * scale,
                  origin.y + (bounds.top - root_->scroll_offset_) * scale,
                  (bounds.right - bounds.left) * scale,
                  (bounds.bottom - bounds.top) * scale};
    return S_OK;
  }
  STDMETHOD(GetEmbeddedFragmentRoots)(SAFEARRAY** roots) override {
    if (roots == nullptr) return E_POINTER;
    *roots = EmptyProviderArray();
    return *roots == nullptr ? E_OUTOFMEMORY : S_OK;
  }
  STDMETHOD(SetFocus)() override { return S_OK; }
  STDMETHOD(get_FragmentRoot)(IRawElementProviderFragmentRoot** root) override {
    if (root == nullptr) return E_POINTER;
    *root = root_;
    (*root)->AddRef();
    return S_OK;
  }
  STDMETHOD(Select)() override {
    root_->SelectItem(item_.candidate_index);
    return S_OK;
  }
  STDMETHOD(AddToSelection)() override { return Select(); }
  STDMETHOD(RemoveFromSelection)() override { return S_OK; }
  STDMETHOD(get_IsSelected)(BOOL* selected) override {
    if (selected == nullptr) return E_POINTER;
    *selected = item_.candidate_index == root_->content_.selected_index ? TRUE : FALSE;
    return S_OK;
  }
  STDMETHOD(get_SelectionContainer)(IRawElementProviderSimple** container) override {
    if (container == nullptr) return E_POINTER;
    *container = root_;
    (*container)->AddRef();
    return S_OK;
  }

  std::size_t candidate_index() const { return item_.candidate_index; }

 private:
  CandidateAccessibilityRoot* root_;
  CandidateWindowItem item_;
  std::size_t position_;
  LONG ref_count_ = 1;
};

CandidateAccessibilityRoot::CandidateAccessibilityRoot(HWND hwnd) : hwnd_(hwnd) {
  ModuleAddRef();
}

CandidateAccessibilityRoot::~CandidateAccessibilityRoot() {
  ModuleRelease();
}

void CandidateAccessibilityRoot::SetLayout(const CandidateLayout& layout, UINT dpi,
                                           float scroll_offset,
                                           float viewport_height) {
  layout_ = layout;
  dpi_ = dpi == 0 ? 96 : dpi;
  scroll_offset_ = scroll_offset;
  viewport_height_ = viewport_height;
}

void CandidateAccessibilityRoot::SetContent(const CandidateWindowContent& content) {
  const std::size_t previous_selection = content_.selected_index;
  content_ = content;
  items_.clear();
  items_.reserve(content.items.size());
  for (std::size_t index = 0; index < content.items.size(); ++index) {
    items_.emplace_back(new CandidateAccessibleItem(this, content.items[index], index));
  }
  if (previous_selection != content.selected_index) {
    for (auto& item : items_) {
      if (item->candidate_index() == content.selected_index) {
        UiaRaiseAutomationEvent(item.Get(), UIA_SelectionItem_ElementSelectedEventId);
        break;
      }
    }
  }
  int runtime_id = 1;
  UiaRaiseStructureChangedEvent(this, StructureChangeType_ChildrenInvalidated,
                                &runtime_id, 1);
}

void CandidateAccessibilityRoot::SetSelectionCallback(
    CandidateWindow::SelectionCallback callback) {
  selection_callback_ = std::move(callback);
}

STDMETHODIMP CandidateAccessibilityRoot::QueryInterface(REFIID riid, void** object) {
  if (object == nullptr) return E_POINTER;
  *object = nullptr;
  if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_IRawElementProviderSimple)) {
    *object = static_cast<IRawElementProviderSimple*>(this);
  } else if (IsEqualIID(riid, IID_IRawElementProviderFragment)) {
    *object = static_cast<IRawElementProviderFragment*>(this);
  } else if (IsEqualIID(riid, IID_IRawElementProviderFragmentRoot)) {
    *object = static_cast<IRawElementProviderFragmentRoot*>(this);
  } else if (IsEqualIID(riid, IID_ISelectionProvider)) {
    *object = static_cast<ISelectionProvider*>(this);
  } else {
    return E_NOINTERFACE;
  }
  AddRef();
  return S_OK;
}

STDMETHODIMP_(ULONG) CandidateAccessibilityRoot::AddRef() {
  return static_cast<ULONG>(InterlockedIncrement(&ref_count_));
}

STDMETHODIMP_(ULONG) CandidateAccessibilityRoot::Release() {
  const LONG count = InterlockedDecrement(&ref_count_);
  if (count == 0) delete this;
  return static_cast<ULONG>(count);
}

STDMETHODIMP CandidateAccessibilityRoot::get_ProviderOptions(ProviderOptions* options) {
  DefaultOptions(options);
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::GetPatternProvider(PATTERNID pattern,
                                                            IUnknown** provider) {
  if (provider == nullptr) return E_POINTER;
  *provider = nullptr;
  if (pattern == UIA_SelectionPatternId) {
    *provider = static_cast<ISelectionProvider*>(this);
    AddRef();
  }
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::GetPropertyValue(PROPERTYID property,
                                                          VARIANT* value) {
  if (value == nullptr) return E_POINTER;
  switch (property) {
    case UIA_NamePropertyId:
      StringVariant(value, RootName(content_));
      break;
    case UIA_AutomationIdPropertyId:
      StringVariant(value, L"IME_Candidate_Window");
      break;
    case UIA_ControlTypePropertyId:
      IntVariant(value, UIA_ListControlTypeId);
      break;
    case UIA_LocalizedControlTypePropertyId:
      StringVariant(value, L"候选列表");
      break;
    case UIA_IsOffscreenPropertyId:
      BoolVariant(value, !IsWindowVisible(hwnd_));
      break;
    case UIA_HasKeyboardFocusPropertyId:
    case UIA_IsKeyboardFocusablePropertyId:
      BoolVariant(value, false);
      break;
    case UIA_IsEnabledPropertyId:
    case UIA_IsControlElementPropertyId:
    case UIA_IsContentElementPropertyId:
      BoolVariant(value, true);
      break;
    case UIA_ItemStatusPropertyId:
      StringVariant(value, content_.status == CandidateWindowStatus::Loading
                               ? L"loading"
                               : content_.status == CandidateWindowStatus::Offline
                                     ? L"offline"
                                     : L"ready");
      break;
    default:
      InitVariant(value);
      break;
  }
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::get_HostRawElementProvider(
    IRawElementProviderSimple** provider) {
  if (provider == nullptr) return E_POINTER;
  *provider = nullptr;
  return S_OK;
}

Microsoft::WRL::ComPtr<IRawElementProviderFragment>
CandidateAccessibilityRoot::ItemAt(std::size_t index) const {
  Microsoft::WRL::ComPtr<IRawElementProviderFragment> result;
  if (index < items_.size()) items_[index]->QueryInterface(IID_PPV_ARGS(&result));
  return result;
}

STDMETHODIMP CandidateAccessibilityRoot::Navigate(NavigateDirection direction,
                                                  IRawElementProviderFragment** fragment) {
  if (fragment == nullptr) return E_POINTER;
  *fragment = nullptr;
  if (direction == NavigateDirection_FirstChild && !items_.empty()) {
    *fragment = ItemAt(0).Detach();
  } else if (direction == NavigateDirection_LastChild && !items_.empty()) {
    *fragment = ItemAt(items_.size() - 1).Detach();
  }
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::GetRuntimeId(SAFEARRAY** runtime_id) {
  if (runtime_id == nullptr) return E_POINTER;
  *runtime_id = RuntimeId(0);
  return *runtime_id == nullptr ? E_OUTOFMEMORY : S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::get_BoundingRectangle(UiaRect* rectangle) {
  if (rectangle == nullptr) return E_POINTER;
  RECT bounds = {};
  if (hwnd_ != nullptr) GetWindowRect(hwnd_, &bounds);
  *rectangle = {static_cast<double>(bounds.left), static_cast<double>(bounds.top),
                static_cast<double>(bounds.right - bounds.left),
                static_cast<double>(bounds.bottom - bounds.top)};
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::GetEmbeddedFragmentRoots(SAFEARRAY** roots) {
  if (roots == nullptr) return E_POINTER;
  *roots = EmptyProviderArray();
  return *roots == nullptr ? E_OUTOFMEMORY : S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::SetFocus() {
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::get_FragmentRoot(
    IRawElementProviderFragmentRoot** root) {
  if (root == nullptr) return E_POINTER;
  *root = this;
  AddRef();
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::ElementProviderFromPoint(
    double x, double y, IRawElementProviderFragment** fragment) {
  if (fragment == nullptr) return E_POINTER;
  *fragment = nullptr;
  RECT bounds = {};
  if (hwnd_ != nullptr) GetWindowRect(hwnd_, &bounds);
  if (x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom) {
    *fragment = this;
    AddRef();
  }
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::GetFocus(IRawElementProviderFragment** fragment) {
  if (fragment == nullptr) return E_POINTER;
  *fragment = nullptr;
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::GetSelection(SAFEARRAY** selection) {
  if (selection == nullptr) return E_POINTER;
  *selection = SafeArrayCreateVector(VT_UNKNOWN, 0, 1);
  if (*selection == nullptr) return E_OUTOFMEMORY;
  LONG index = 0;
  bool found = false;
  for (auto& item : items_) {
    if (item->candidate_index() == content_.selected_index) {
      SafeArrayPutElement(*selection, &index,
                          static_cast<IRawElementProviderSimple*>(item.Get()));
      found = true;
      break;
    }
  }
  if (!found) SafeArrayDestroy(*selection);
  if (!found) {
    *selection = SafeArrayCreateVector(VT_UNKNOWN, 0, 0);
    if (*selection == nullptr) return E_OUTOFMEMORY;
  }
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::get_CanSelectMultiple(BOOL* value) {
  if (value == nullptr) return E_POINTER;
  *value = FALSE;
  return S_OK;
}

STDMETHODIMP CandidateAccessibilityRoot::get_IsSelectionRequired(BOOL* value) {
  if (value == nullptr) return E_POINTER;
  *value = TRUE;
  return S_OK;
}

void CandidateAccessibilityRoot::SelectItem(std::size_t index) {
  content_.selected_index = index;
  if (selection_callback_) selection_callback_(index);
  for (auto& item : items_) {
    if (item->candidate_index() == index) {
      UiaRaiseAutomationEvent(item.Get(), UIA_SelectionItem_ElementSelectedEventId);
      break;
    }
  }
}

}  // namespace llm_ime
