#pragma once

#include <Windows.h>
#include <msctf.h>

namespace llm_ime {

HRESULT CreateDisplayAttributeInfo(REFGUID guid,
                                   ITfDisplayAttributeInfo** info);
HRESULT CreateDisplayAttributeEnum(IEnumTfDisplayAttributeInfo** enumerator);

}  // namespace llm_ime
