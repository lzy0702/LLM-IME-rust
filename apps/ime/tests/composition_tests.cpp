#include <Windows.h>
#include <msctf.h>
#include <wrl/client.h>

#include <iostream>
#include <stdexcept>
#include <string>

#include "llm_ime/candidate_position.h"
#include "llm_ime/composition_controller.h"

namespace {

using Microsoft::WRL::ComPtr;

void Require(bool condition, const char* message) {
  if (!condition) throw std::runtime_error(message);
}

struct Document {
  std::wstring text;
  std::wstring composition_base;
  LONG attribute = 0;
  ULONG selections = 0;
  ULONG collapses = 0;
  ULONG ended = 0;
  ComPtr<ITfComposition> last_composition;
  RECT caret = {100, 200, 120, 220};
  HRESULT edit_hr = S_OK;
  HRESULT caret_hr = S_OK;
  BOOL caret_clipped = FALSE;
  HWND view_window = nullptr;
};

class MockRange final : public ITfRange {
 public:
  explicit MockRange(Document& document) : document_(document) {}

  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfRange)) {
      *object = static_cast<ITfRange*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override {
    const ULONG count = --ref_count_;
    if (count == 0) delete this;
    return count;
  }
  STDMETHOD(GetText)(TfEditCookie, DWORD, WCHAR*, ULONG, ULONG*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(SetText)(TfEditCookie, DWORD, const WCHAR* text, LONG count) override {
    document_.text = document_.composition_base;
    if (count > 0) document_.text.append(text, static_cast<size_t>(count));
    return S_OK;
  }
  STDMETHOD(GetFormattedText)(TfEditCookie, IDataObject**) override { return E_NOTIMPL; }
  STDMETHOD(GetEmbedded)(TfEditCookie, REFGUID, REFIID, IUnknown**) override {
    return E_NOTIMPL;
  }
  STDMETHOD(InsertEmbedded)(TfEditCookie, DWORD, IDataObject*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(ShiftStart)(TfEditCookie, LONG, LONG*, const TF_HALTCOND*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(ShiftEnd)(TfEditCookie, LONG, LONG*, const TF_HALTCOND*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(ShiftStartToRange)(TfEditCookie, ITfRange*, TfAnchor) override {
    return E_NOTIMPL;
  }
  STDMETHOD(ShiftEndToRange)(TfEditCookie, ITfRange*, TfAnchor) override {
    return E_NOTIMPL;
  }
  STDMETHOD(ShiftStartRegion)(TfEditCookie, TfShiftDir, BOOL*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(ShiftEndRegion)(TfEditCookie, TfShiftDir, BOOL*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(IsEmpty)(TfEditCookie, BOOL* empty) override {
    if (empty == nullptr) return E_POINTER;
    *empty = document_.text.empty() ? TRUE : FALSE;
    return S_OK;
  }
  STDMETHOD(Collapse)(TfEditCookie, TfAnchor anchor) override {
    Require(anchor == TF_ANCHOR_END, "Caret was not collapsed to the preedit end");
    ++document_.collapses;
    return S_OK;
  }
  STDMETHOD(IsEqualStart)(TfEditCookie, ITfRange*, TfAnchor, BOOL*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(IsEqualEnd)(TfEditCookie, ITfRange*, TfAnchor, BOOL*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(CompareStart)(TfEditCookie, ITfRange*, TfAnchor, LONG*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(CompareEnd)(TfEditCookie, ITfRange*, TfAnchor, LONG*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(AdjustForInsert)(TfEditCookie, ULONG, BOOL*) override { return E_NOTIMPL; }
  STDMETHOD(GetGravity)(TfGravity*, TfGravity*) override { return E_NOTIMPL; }
  STDMETHOD(SetGravity)(TfEditCookie, TfGravity, TfGravity) override {
    return E_NOTIMPL;
  }
  STDMETHOD(Clone)(ITfRange**) override { return E_NOTIMPL; }
  STDMETHOD(GetContext)(ITfContext**) override { return E_NOTIMPL; }

 private:
  Document& document_;
  ULONG ref_count_ = 1;
};

class MockProperty final : public ITfProperty {
 public:
  explicit MockProperty(Document& document) : document_(document) {}
  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfProperty)) {
      *object = static_cast<ITfProperty*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override {
    const ULONG count = --ref_count_;
    if (count == 0) delete this;
    return count;
  }
  STDMETHOD(GetType)(GUID* guid) override {
    if (guid == nullptr) return E_POINTER;
    *guid = GUID_PROP_ATTRIBUTE;
    return S_OK;
  }
  STDMETHOD(EnumRanges)(TfEditCookie, IEnumTfRanges**, ITfRange*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(GetValue)(TfEditCookie, ITfRange*, VARIANT* value) override {
    if (value == nullptr) return E_POINTER;
    value->vt = VT_I4;
    value->lVal = document_.attribute;
    return S_OK;
  }
  STDMETHOD(GetContext)(ITfContext**) override { return E_NOTIMPL; }
  STDMETHOD(FindRange)(TfEditCookie, ITfRange*, ITfRange**, TfAnchor) override {
    return E_NOTIMPL;
  }
  STDMETHOD(SetValueStore)(TfEditCookie, ITfRange*, ITfPropertyStore*) override {
    return E_NOTIMPL;
  }
  STDMETHOD(SetValue)(TfEditCookie, ITfRange*, const VARIANT* value) override {
    if (value == nullptr || value->vt != VT_I4) return E_INVALIDARG;
    document_.attribute = value->lVal;
    return S_OK;
  }
  STDMETHOD(Clear)(TfEditCookie, ITfRange*) override {
    document_.attribute = 0;
    return S_OK;
  }

 private:
  Document& document_;
  ULONG ref_count_ = 1;
};

class MockComposition final : public ITfComposition {
 public:
  MockComposition(ITfRange* range, ITfCompositionSink* sink, Document& document)
      : range_(range), sink_(sink), document_(document) {
    document_.composition_base = document_.text;
  }
  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfComposition)) {
      *object = static_cast<ITfComposition*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override {
    const ULONG count = --ref_count_;
    if (count == 0) delete this;
    return count;
  }
  STDMETHOD(GetRange)(ITfRange** range) override {
    if (range == nullptr) return E_POINTER;
    *range = range_.Get();
    (*range)->AddRef();
    return S_OK;
  }
  STDMETHOD(ShiftStart)(TfEditCookie, ITfRange*) override { return E_NOTIMPL; }
  STDMETHOD(ShiftEnd)(TfEditCookie, ITfRange*) override { return E_NOTIMPL; }
  STDMETHOD(EndComposition)(TfEditCookie cookie) override {
    ++document_.ended;
    if (sink_ != nullptr) sink_->OnCompositionTerminated(cookie, this);
    return S_OK;
  }

 private:
  ComPtr<ITfRange> range_;
  ITfCompositionSink* sink_;
  Document& document_;
  ULONG ref_count_ = 1;
};

class MockContextView final : public ITfContextView {
 public:
  explicit MockContextView(Document& document) : document_(document) {}
  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfContextView)) {
      *object = static_cast<ITfContextView*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override {
    const ULONG count = --ref_count_;
    if (count == 0) delete this;
    return count;
  }
  STDMETHOD(GetRangeFromPoint)(TfEditCookie, const POINT*, DWORD, ITfRange**) override {
    return E_NOTIMPL;
  }
  STDMETHOD(GetTextExt)(TfEditCookie, ITfRange* range, RECT* rect,
                        BOOL* clipped) override {
    if (range == nullptr || rect == nullptr || clipped == nullptr) return E_POINTER;
    if (FAILED(document_.caret_hr)) return document_.caret_hr;
    *rect = document_.caret;
    *clipped = document_.caret_clipped;
    return S_OK;
  }
  STDMETHOD(GetScreenExt)(RECT* rect) override {
    if (rect == nullptr) return E_POINTER;
    *rect = {0, 0, 1000, 800};
    return S_OK;
  }
  STDMETHOD(GetWnd)(HWND* hwnd) override {
    if (hwnd == nullptr) return E_POINTER;
    *hwnd = document_.view_window;
    return S_OK;
  }

 private:
  Document& document_;
  ULONG ref_count_ = 1;
};

class MockContext final : public ITfContext,
                          public ITfInsertAtSelection,
                          public ITfContextComposition {
 public:
  explicit MockContext(Document& document) : document_(document) {
    property_.Attach(new MockProperty(document));
    view_.Attach(new MockContextView(document));
  }
  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfContext)) {
      *object = static_cast<ITfContext*>(this);
    } else if (IsEqualIID(riid, IID_ITfInsertAtSelection)) {
      *object = static_cast<ITfInsertAtSelection*>(this);
    } else if (IsEqualIID(riid, IID_ITfContextComposition)) {
      *object = static_cast<ITfContextComposition*>(this);
    } else {
      return E_NOINTERFACE;
    }
    AddRef();
    return S_OK;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override {
    const ULONG count = --ref_count_;
    if (count == 0) delete this;
    return count;
  }
  STDMETHOD(RequestEditSession)(TfClientId, ITfEditSession* session, DWORD flags,
                                HRESULT* session_hr) override {
    if (session == nullptr || session_hr == nullptr) return E_POINTER;
    if (FAILED(document_.edit_hr)) return document_.edit_hr;
    Require((flags & TF_ES_SYNC) != 0 &&
                ((flags & TF_ES_READWRITE) != 0 || (flags & TF_ES_READ) != 0),
            "Document access was not a synchronous edit session");
    *session_hr = session->DoEditSession(42);
    return S_OK;
  }
  STDMETHOD(InWriteSession)(TfClientId, BOOL*) override { return E_NOTIMPL; }
  STDMETHOD(GetSelection)(TfEditCookie, ULONG, ULONG count, TF_SELECTION* selection,
                          ULONG* fetched) override {
    if (selection == nullptr || fetched == nullptr || count == 0) return E_POINTER;
    selection[0].range = new MockRange(document_);
    selection[0].style = {};
    *fetched = 1;
    return S_OK;
  }
  STDMETHOD(SetSelection)(TfEditCookie, ULONG count, const TF_SELECTION*) override {
    Require(count == 1, "Unexpected TSF selection count");
    ++document_.selections;
    return S_OK;
  }
  STDMETHOD(GetStart)(TfEditCookie, ITfRange**) override { return E_NOTIMPL; }
  STDMETHOD(GetEnd)(TfEditCookie, ITfRange**) override { return E_NOTIMPL; }
  STDMETHOD(GetActiveView)(ITfContextView** view) override {
    if (view == nullptr) return E_POINTER;
    *view = view_.Get();
    (*view)->AddRef();
    return S_OK;
  }
  STDMETHOD(EnumViews)(IEnumTfContextViews**) override { return E_NOTIMPL; }
  STDMETHOD(GetStatus)(TF_STATUS*) override { return E_NOTIMPL; }
  STDMETHOD(GetProperty)(REFGUID guid, ITfProperty** property) override {
    if (property == nullptr) return E_POINTER;
    if (!IsEqualGUID(guid, GUID_PROP_ATTRIBUTE)) return E_INVALIDARG;
    *property = property_.Get();
    (*property)->AddRef();
    return S_OK;
  }
  STDMETHOD(GetAppProperty)(REFGUID, ITfReadOnlyProperty**) override { return E_NOTIMPL; }
  STDMETHOD(TrackProperties)(const GUID**, ULONG, const GUID**, ULONG,
                             ITfReadOnlyProperty**) override {
    return E_NOTIMPL;
  }
  STDMETHOD(EnumProperties)(IEnumTfProperties**) override { return E_NOTIMPL; }
  STDMETHOD(GetDocumentMgr)(ITfDocumentMgr**) override { return E_NOTIMPL; }
  STDMETHOD(CreateRangeBackup)(TfEditCookie, ITfRange*, ITfRangeBackup**) override {
    return E_NOTIMPL;
  }
  STDMETHOD(InsertTextAtSelection)(TfEditCookie, DWORD flags, const WCHAR* text,
                                   LONG count, ITfRange** range) override {
    if (range == nullptr) return E_POINTER;
    if ((flags & TF_IAS_QUERYONLY) == 0 && count > 0) {
      document_.text.append(text, static_cast<size_t>(count));
    }
    *range = new MockRange(document_);
    return S_OK;
  }
  STDMETHOD(InsertEmbeddedAtSelection)(TfEditCookie, DWORD, IDataObject*,
                                       ITfRange**) override {
    return E_NOTIMPL;
  }
  STDMETHOD(StartComposition)(TfEditCookie, ITfRange* range,
                              ITfCompositionSink* sink,
                              ITfComposition** composition) override {
    if (composition == nullptr) return E_POINTER;
    auto* created = new MockComposition(range, sink, document_);
    document_.last_composition = created;
    *composition = created;
    return S_OK;
  }
  STDMETHOD(EnumCompositions)(IEnumITfCompositionView**) override { return E_NOTIMPL; }
  STDMETHOD(FindComposition)(TfEditCookie, ITfRange*,
                             IEnumITfCompositionView**) override {
    return E_NOTIMPL;
  }
  STDMETHOD(TakeOwnership)(TfEditCookie, ITfCompositionView*, ITfCompositionSink*,
                           ITfComposition**) override {
    return E_NOTIMPL;
  }

 private:
  Document& document_;
  ComPtr<ITfProperty> property_;
  ComPtr<ITfContextView> view_;
  ULONG ref_count_ = 1;
};

class MockSink final : public ITfCompositionSink {
 public:
  STDMETHOD(QueryInterface)(REFIID riid, void** object) override {
    if (object == nullptr) return E_POINTER;
    *object = nullptr;
    if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_ITfCompositionSink)) {
      *object = static_cast<ITfCompositionSink*>(this);
      AddRef();
      return S_OK;
    }
    return E_NOINTERFACE;
  }
  STDMETHOD_(ULONG, AddRef)() override { return ++ref_count_; }
  STDMETHOD_(ULONG, Release)() override {
    const ULONG count = --ref_count_;
    if (count == 0) delete this;
    return count;
  }
  STDMETHOD(OnCompositionTerminated)(TfEditCookie cookie, ITfComposition* composition) override {
    const bool expected = controller->ending();
    controller->OnCompositionTerminated(cookie, composition);
    if (!expected) ++unexpected_terminations;
    return S_OK;
  }

  llm_ime::CompositionController* controller = nullptr;
  ULONG unexpected_terminations = 0;

 private:
  ULONG ref_count_ = 1;
};

void TestComposition() {
  Document document;
  ComPtr<MockSink> sink;
  sink.Attach(new MockSink());
  llm_ime::CompositionController controller(sink.Get());
  sink->controller = &controller;
  ComPtr<MockContext> context;
  context.Attach(new MockContext(document));

  Require(SUCCEEDED(controller.StartOrUpdate(context.Get(), 1, L"ni", 77)),
          "StartComposition edit session failed");
  Require(controller.composing() && document.text == L"ni" &&
              document.attribute == 77 && document.selections == 1,
          "Initial inline preedit/attribute/caret is incorrect");
  ComPtr<ITfContextView> view;
  RECT caret = {};
  Require(SUCCEEDED(context->GetActiveView(&view)) &&
              SUCCEEDED(llm_ime::GetCandidateCaretRect(
                  context.Get(), controller.composition(), view.Get(), 1, &caret)) &&
              caret.left == document.caret.left && caret.bottom == document.caret.bottom,
          "Candidate caret read-only edit session failed");
  Require(SUCCEEDED(controller.StartOrUpdate(context.Get(), 1, L"nihao", 77)),
          "Composition update failed");
  Require(document.text == L"nihao" && document.selections == 2,
          "Updated inline preedit is incorrect");

  Require(SUCCEEDED(controller.Commit(context.Get(), 1, L"你好")),
          "Composition commit failed");
  Require(!controller.composing() && document.text == L"你好" &&
              document.attribute == 0 && document.ended == 1 &&
              sink->unexpected_terminations == 0,
          "Commit did not replace preedit and cleanly end composition");

  Require(SUCCEEDED(controller.StartOrUpdate(context.Get(), 1, L"cancel", 77)),
          "Second composition did not start");
  Require(SUCCEEDED(controller.Cancel(1)) && document.text == L"你好" &&
              document.attribute == 0 && document.ended == 2 &&
              sink->unexpected_terminations == 0,
          "Cancel did not clear preedit and end composition");

  Require(SUCCEEDED(controller.Commit(context.Get(), 1, L"direct")) &&
              document.text == L"你好direct",
          "Direct commit without a composition failed");

  Require(SUCCEEDED(controller.StartOrUpdate(context.Get(), 1, L"external", 77)),
          "External-termination composition did not start");
  Require(SUCCEEDED(document.last_composition->EndComposition(42)),
          "Mock external termination failed");
  Require(!controller.composing() && sink->unexpected_terminations == 1,
          "Unexpected host termination did not reset controller state");
}

void TestPartialComposition() {
  Document document;
  ComPtr<MockSink> sink;
  sink.Attach(new MockSink());
  llm_ime::CompositionController controller(sink.Get());
  sink->controller = &controller;
  ComPtr<MockContext> context;
  context.Attach(new MockContext(document));

  Require(SUCCEEDED(controller.StartOrUpdate(context.Get(), 1, L"quanjiaobiaodian", 77)),
          "Partial test composition did not start");
  Require(SUCCEEDED(controller.CommitPartial(context.Get(), 1, L"拳脚",
                                              L"biaodianfuhao", 77)),
          "CommitPartial edit session failed");
  Require(controller.composing() && document.text == L"拳脚biaodianfuhao" &&
              document.attribute == 77 && document.ended == 1,
          "Partial prefix/remaining composition sequence is incorrect");
  Require(SUCCEEDED(controller.Commit(context.Get(), 1, L"标点符号")) &&
              document.text == L"拳脚标点符号" && document.ended == 2 &&
              sink->unexpected_terminations == 0,
          "Final commit after partial failed");
}

void TestCandidateCaretFailures() {
  Document document;
  ComPtr<MockContext> context;
  context.Attach(new MockContext(document));
  ComPtr<ITfContextView> view;
  Require(SUCCEEDED(context->GetActiveView(&view)),
          "Caret failure test could not get its view");

  document.caret_hr = TF_E_NOLAYOUT;
  RECT caret = {1, 2, 3, 4};
  bool usable = true;
  Require(llm_ime::GetCandidateCaretRect(context.Get(), nullptr, view.Get(), 1,
                                         &caret, &usable) == TF_E_NOLAYOUT &&
              !usable,
          "TF_E_NOLAYOUT was reported as a usable caret");

  document.caret_hr = S_OK;
  document.caret = {13, 9, 13, 30};
  document.view_window = reinterpret_cast<HWND>(0x2c1ba2);
  usable = true;
  Require(SUCCEEDED(llm_ime::GetCandidateCaretRect(context.Get(), nullptr,
                                                   view.Get(), 1, &caret,
                                                   &usable)) &&
              !usable,
          "Degenerate rectangle from a secondary view was accepted");
  HWND view_window = nullptr;
  Require(SUCCEEDED(view->GetWnd(&view_window)) &&
              view_window == document.view_window,
          "Secondary view identity was not propagated");

  document.caret = {13, 9, 20, 30};
  document.caret_clipped = TRUE;
  usable = true;
  Require(SUCCEEDED(llm_ime::GetCandidateCaretRect(context.Get(), nullptr,
                                                   view.Get(), 1, &caret,
                                                   &usable)) &&
              !usable,
          "Clipped rectangle was accepted as usable");
}

void TestContextReplacementRestartsComposition() {
  Document old_document;
  Document current_document;
  ComPtr<MockSink> sink;
  sink.Attach(new MockSink());
  llm_ime::CompositionController controller(sink.Get());
  sink->controller = &controller;
  ComPtr<MockContext> old_context;
  old_context.Attach(new MockContext(old_document));
  ComPtr<MockContext> current_context;
  current_context.Attach(new MockContext(current_document));

  Require(SUCCEEDED(controller.StartOrUpdate(old_context.Get(), 1, L"n", 77)),
          "Context restart test could not start its old composition");
  old_document.edit_hr = TF_E_DISCONNECTED;
  Require(SUCCEEDED(controller.StartOrUpdate(current_context.Get(), 1, L"ni", 77)) &&
              current_document.text == L"ni" && controller.composing() &&
              controller.context() == current_context.Get(),
          "A disconnected old context blocked composition restart in the current document");
}

void TestContextReplacementCommitsToCurrentDocument() {
  Document old_document;
  Document current_document;
  ComPtr<MockSink> sink;
  sink.Attach(new MockSink());
  llm_ime::CompositionController controller(sink.Get());
  sink->controller = &controller;
  ComPtr<MockContext> old_context;
  old_context.Attach(new MockContext(old_document));
  ComPtr<MockContext> current_context;
  current_context.Attach(new MockContext(current_document));

  Require(SUCCEEDED(controller.StartOrUpdate(old_context.Get(), 1, L"ni", 77)),
          "Context replacement test could not start its old composition");
  old_document.edit_hr = TF_E_NOLOCK;
  Require(SUCCEEDED(controller.Commit(current_context.Get(), 1, L"\u4f60")) &&
              current_document.text == L"\u4f60" && !controller.composing(),
          "A stale old context blocked commit to the current document");
}

}  // namespace

int wmain() {
  try {
    TestComposition();
    TestPartialComposition();
    TestCandidateCaretFailures();
    TestContextReplacementRestartsComposition();
    TestContextReplacementCommitsToCurrentDocument();
    std::cout << "LLM IME composition edit-session tests passed\n";
    return 0;
  } catch (const std::exception& error) {
    std::cerr << "Composition test failed: " << error.what() << '\n';
    return 1;
  }
}
