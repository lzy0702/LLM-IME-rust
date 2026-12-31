' Start llm-ime backend as an independent hidden process (survives the launching shell).
' Device selection: default cpu, then repo-level backend-launch.env, then the per-session
' backend-launch.env in LLM_IME_DATA_DIR (written by the admin page /api/settings device).
' The C++ backend (apps/backend-cpp) is the only backend; it honours LLM_IME_DEVICE
' (cpu|igpu|npu|dgpu|cuda) and LLM_IME_PIPE.
Option Explicit

Dim sh, fso, scriptsDir, repo, dataDir, shell, legacyDevice

Set sh = CreateObject("WScript.Shell")
Set fso = CreateObject("Scripting.FileSystemObject")
scriptsDir = Left(WScript.ScriptFullName, InStrRev(WScript.ScriptFullName, "\") - 1)
repo = Left(scriptsDir, InStrRev(scriptsDir, "\") - 1)
sh.CurrentDirectory = repo
LoadEnvFile fso, sh, fso.BuildPath(repo, "backend-launch.env")
dataDir = sh.Environment("PROCESS").Item("LLM_IME_DATA_DIR")
If dataDir = "" Then dataDir = sh.ExpandEnvironmentStrings("%LOCALAPPDATA%\llm-ime")
LoadEnvFile fso, sh, fso.BuildPath(dataDir, "backend-launch.env")
' Legacy configs used LLM_IME_BACKEND=npu/igpu/... to pick the device; map it when
' LLM_IME_DEVICE is absent, then default to cpu (the packaged baseline).
If sh.Environment("PROCESS").Item("LLM_IME_DEVICE") = "" Then
  legacyDevice = LCase(sh.Environment("PROCESS").Item("LLM_IME_BACKEND"))
  If legacyDevice = "cpu" Or legacyDevice = "igpu" Or legacyDevice = "npu" Or _
     legacyDevice = "dgpu" Or legacyDevice = "cuda" Or legacyDevice = "gpu" Or _
     legacyDevice = "vulkan" Then
    sh.Environment("PROCESS").Item("LLM_IME_DEVICE") = legacyDevice
  End If
End If
If sh.Environment("PROCESS").Item("LLM_IME_DEVICE") = "" Then
  sh.Environment("PROCESS").Item("LLM_IME_DEVICE") = "cpu"
End If
' OpenVINO runtime DLLs are not on PATH by default; without them the C++ backend exits
' silently when it tries to load ggml-openvino.dll. The persistent graph cache dirs are
' set here too so a restart through this launcher reuses compiled prefill/decode graphs.
SetupOpenVino fso, sh, repo, dataDir
shell = "powershell.exe"
If fso.FileExists(sh.ExpandEnvironmentStrings("%ProgramFiles%") & "\PowerShell\7\pwsh.exe") Then shell = "pwsh.exe"
sh.Run "cmd.exe /c " & shell & " -NoProfile -ExecutionPolicy Bypass -File """ & repo & "\apps\backend-cpp\start.ps1""", 0, False

Sub LoadEnvFile(fso, sh, envPath)
  Dim envFile, line, parts
  If Not fso.FileExists(envPath) Then Exit Sub
  Set envFile = fso.OpenTextFile(envPath, 1)
  Do Until envFile.AtEndOfStream
    line = Trim(envFile.ReadLine)
    If Len(line) > 0 And InStr(line, "=") > 1 Then
      parts = Split(line, "=", 2)
      sh.Environment("PROCESS").Item(parts(0)) = parts(1)
    End If
  Loop
  envFile.Close
End Sub

Function OpenVinoRuntimeOk(fso, root)
  OpenVinoRuntimeOk = False
  If root = "" Then Exit Function
  If fso.FileExists(fso.BuildPath(root, "runtime\bin\intel64\Release\openvino.dll")) Then
    OpenVinoRuntimeOk = True
  ElseIf fso.FileExists(fso.BuildPath(root, "openvino.dll")) Then
    OpenVinoRuntimeOk = True
  End If
End Function

Function FindOpenVinoIn(fso, toolsDir)
  Dim subFolder
  FindOpenVinoIn = ""
  If toolsDir = "" Then Exit Function
  If Not fso.FolderExists(toolsDir) Then Exit Function
  For Each subFolder In fso.GetFolder(toolsDir).SubFolders
    If LCase(Left(subFolder.Name, 8)) = "openvino" Then
      If OpenVinoRuntimeOk(fso, subFolder.Path) Then
        FindOpenVinoIn = subFolder.Path
        Exit Function
      End If
    End If
  Next
End Function

Sub AddPathEntry(sh, entry)
  Dim pathValue
  If entry = "" Then Exit Sub
  pathValue = sh.Environment("PROCESS").Item("PATH")
  If InStr(1, LCase(pathValue), LCase(entry)) = 0 Then
    sh.Environment("PROCESS").Item("PATH") = entry & ";" & pathValue
  End If
End Sub

' Locate the OpenVINO toolkit (INTEL_OPENVINO_DIR, deployment .tools/openvino*, or a
' package-local openvino folder), prepend its runtime bin dirs to PATH, and point the
' ggml-openvino caches at a persistent per-session directory (LLM_IME_OV_CACHE overrides).
Sub SetupOpenVino(fso, sh, repo, dataDir)
  Dim root, cacheBase, parent, candidate
  root = sh.Environment("PROCESS").Item("INTEL_OPENVINO_DIR")
  If Not OpenVinoRuntimeOk(fso, root) Then
    root = ""
    parent = fso.GetParentFolderName(repo)
    candidate = FindOpenVinoIn(fso, fso.BuildPath(parent, ".tools"))
    If candidate = "" Then candidate = FindOpenVinoIn(fso, fso.BuildPath(repo, ".tools"))
    If candidate = "" Then
      If OpenVinoRuntimeOk(fso, fso.BuildPath(parent, "openvino")) Then candidate = fso.BuildPath(parent, "openvino")
    End If
    If candidate = "" Then
      If OpenVinoRuntimeOk(fso, fso.BuildPath(repo, "openvino")) Then candidate = fso.BuildPath(repo, "openvino")
    End If
    root = candidate
  End If
  If root <> "" Then
    If fso.FolderExists(fso.BuildPath(root, "runtime\bin\intel64\Release")) Then
      AddPathEntry sh, fso.BuildPath(root, "runtime\bin\intel64\Release")
    End If
    If fso.FolderExists(fso.BuildPath(root, "runtime\3rdparty\tbb\bin")) Then
      AddPathEntry sh, fso.BuildPath(root, "runtime\3rdparty\tbb\bin")
    End If
  End If
  cacheBase = sh.Environment("PROCESS").Item("LLM_IME_OV_CACHE")
  If cacheBase = "" Then cacheBase = fso.BuildPath(dataDir, "ov-cache")
  If sh.Environment("PROCESS").Item("GGML_OPENVINO_CACHE_DIR") = "" Then
    sh.Environment("PROCESS").Item("GGML_OPENVINO_CACHE_DIR") = cacheBase
  End If
  If sh.Environment("PROCESS").Item("GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR") = "" Then
    sh.Environment("PROCESS").Item("GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR") = fso.BuildPath(cacheBase, "models")
  End If
End Sub