#include "llm_ime/display_attribute.h"

#include <OleAuto.h>

#include <new>

#include "llm_ime/globals.h"

namespace llm_ime {
namespace {

class DisplayAttributeInfo final : public ITfDisplayAttributeInfo {
 public:
  DisplayAttributeInfo() { ModuleAddRef(); }
  ~DisplayAttributeInfo() { ModuleRelease(); }

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) ||
        IsEqualIID(riid, IID_ITfDisplayAttributeInfo)) {
      *object = static_cast<ITfDisplayAttributeInfo*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }

  STDMETHOD_(ULONG, AddRef)() override {
    return static_cast<ULONG>(InterlockedIncrement(&ref_count_));
  }

  STDMETHOD_(ULONG, Release)() override {
    const LONG count = InterlockedDecrement(&ref_count_);
    if (count == 0) delete this;
    return static_cast<ULONG>(count);
  }

  STDMETHOD(GetGUID)(GUID* guid) override {
    if (guid == nullptr) return E_POINTER;
    *guid = kDisplayAttributeGuid;
    return S_OK;
  }

  STDMETHOD(GetDescription)(BSTR* description) override {
    if (description == nullptr) return E_POINTER;
    *description = SysAllocString(L"LLM IME inline preedit");
    return *description == nullptr ? E_OUTOFMEMORY : S_OK;
  }

  STDMETHOD(GetAttributeInfo)(TF_DISPLAYATTRIBUTE* attribute) override {
    if (attribute == nullptr) return E_POINTER;
    *attribute = {
        {TF_CT_NONE, 0},
        {TF_CT_NONE, 0},
        TF_LS_SOLID,
        FALSE,
        {TF_CT_NONE, 0},
        TF_ATTR_INPUT,
    };
    return S_OK;
  }

  STDMETHOD(SetAttributeInfo)(const TF_DISPLAYATTRIBUTE*) override {
    return E_NOTIMPL;
  }

  STDMETHOD(Reset)() override { return S_OK; }

 private:
  LONG ref_count_ = 1;
};

class DisplayAttributeEnum final : public IEnumTfDisplayAttributeInfo {
 public:
  DisplayAttributeEnum() { ModuleAddRef(); }
  ~DisplayAttributeEnum() { ModuleRelease(); }

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) ||
        IsEqualIID(riid, IID_IEnumTfDisplayAttributeInfo)) {
      *object = static_cast<IEnumTfDisplayAttributeInfo*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }

  STDMETHOD_(ULONG, AddRef)() override {
    return static_cast<ULONG>(InterlockedIncrement(&ref_count_));
  }

  STDMETHOD_(ULONG, Release)() override {
    const LONG count = InterlockedDecrement(&ref_count_);
    if (count == 0) delete this;
    return static_cast<ULONG>(count);
  }

  STDMETHOD(Clone)(IEnumTfDisplayAttributeInfo** enumerator) override {
    if (enumerator == nullptr) return E_POINTER;
    auto* clone = new (std::nothrow) DisplayAttributeEnum();
    if (clone == nullptr) return E_OUTOFMEMORY;
    clone->index_ = index_;
    *enumerator = clone;
    return S_OK;
  }

  STDMETHOD(Next)(ULONG count, ITfDisplayAttributeInfo** info,
                  ULONG* fetched) override {
    if (info == nullptr || count == 0) return E_POINTER;
    ULONG produced = 0;
    while (produced < count && index_ == 0) {
      ++index_;
      const HRESULT hr = CreateDisplayAttributeInfo(kDisplayAttributeGuid,
                                                    &info[produced]);
      if (FAILED(hr)) {
        if (fetched != nullptr) *fetched = produced;
        return hr;
      }
      ++produced;
    }
    if (fetched != nullptr) *fetched = produced;
    return produced == count ? S_OK : S_FALSE;
  }

  STDMETHOD(Reset)() override {
    index_ = 0;
    return S_OK;
  }

  STDMETHOD(Skip)(ULONG count) override {
    if (count == 0) return S_OK;
    if (index_ != 0) return S_FALSE;
    index_ = 1;
    return count == 1 ? S_OK : S_FALSE;
  }

 private:
  LONG ref_count_ = 1;
  ULONG index_ = 0;
};

}  // namespace

HRESULT CreateDisplayAttributeInfo(REFGUID guid,
                                   ITfDisplayAttributeInfo** info) {
  if (info == nullptr) return E_POINTER;
  *info = nullptr;
  if (!IsEqualGUID(guid, kDisplayAttributeGuid)) return E_INVALIDARG;
  auto* result = new (std::nothrow) DisplayAttributeInfo();
  if (result == nullptr) return E_OUTOFMEMORY;
  *info = result;
  return S_OK;
}

HRESULT CreateDisplayAttributeEnum(IEnumTfDisplayAttributeInfo** enumerator) {
  if (enumerator == nullptr) return E_POINTER;
  auto* result = new (std::nothrow) DisplayAttributeEnum();
  if (result == nullptr) return E_OUTOFMEMORY;
  *enumerator = result;
  return S_OK;
}

}  // namespace llm_ime
