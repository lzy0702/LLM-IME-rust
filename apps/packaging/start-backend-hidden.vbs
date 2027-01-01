' Start the packaged llm-ime C++ backend as an independent hidden process.
' Layout: <root>\backend\llm_ime_backend.exe, assets\, model\, web\, openvino\ (runtime DLLs)
' Default model: backend\model-default.txt (single line, file name under model\) when it names
' an existing file; otherwise the first .gguf in model\ sorted by name, matching the backend's
' ScanModelCatalog. Only an empty model directory keeps the historical 0.8.0 MNN name.
' backend-launch.env files load after this and can override LLM_IME_MODEL (that is how the
' dual package switches to the other bundled model).
' Device selection: backend-launch.env (repo/root) then the per-session env in the data dir.
Option Explicit

Dim shell, fso, scriptDir, backendDir, configPath, lines, dataDir, pipePath
Dim cacheBase, currentSessionId
Dim exePath, modelPath, assetsPath, webPath, openvinoPath, command, legacyDevice, defaultModelName, logPath, q, ts
Dim modelDirPath, firstModelName, modelFile

Set shell = CreateObject("WScript.Shell")
Set fso = CreateObject("Scripting.FileSystemObject")
scriptDir = fso.GetParentFolderName(WScript.ScriptFullName)
backendDir = fso.BuildPath(scriptDir, "backend")
configPath = fso.BuildPath(scriptDir, "backend-launch.txt")
If Not fso.FileExists(configPath) Then
  WScript.Echo "Missing backend launch config: " & configPath
  WScript.Quit 1
End If
Dim cfgLines
lines = Replace(Replace(fso.OpenTextFile(configPath, 1).ReadAll, vbCrLf, vbLf), vbCr, vbLf)
cfgLines = Split(lines, vbLf)
If UBound(cfgLines) < 4 Then
  WScript.Echo "Malformed backend launch config: " & configPath
  WScript.Quit 1
End If
dataDir = Trim(cfgLines(3))
pipePath = Trim(cfgLines(4))
dataDir = Replace(dataDir, "/", "\")
If Len(dataDir) > 3 And Right(dataDir, 1) = "\" Then
  dataDir = Left(dataDir, Len(dataDir) - 1)
End If
' The frontend launcher passes session-correct values in the child environment;
' they win over the baked file lines (which carry the install-time session id).
If Len(shell.Environment("PROCESS").Item("LLM_IME_DATA_DIR")) > 0 Then
  dataDir = shell.Environment("PROCESS").Item("LLM_IME_DATA_DIR")
End If
If Len(shell.Environment("PROCESS").Item("LLM_IME_PIPE")) > 0 Then
  pipePath = shell.Environment("PROCESS").Item("LLM_IME_PIPE")
End If
' A later logon may run under a different session id: retarget baked per-session
' values to the CURRENT session so the frontend (which derives its pipe and data
' dir from its own process session) can reach this backend. Custom values pass.
currentSessionId = GetCurrentSessionId()
If Len(currentSessionId) > 0 Then
  dataDir = RetargetSessionDir(dataDir, currentSessionId)
  pipePath = RetargetSessionPipe(pipePath, currentSessionId)
End If
' The backend-run log, discovery and runtime launch config live under the data
' dir; it may not exist yet in a fresh session (cmd redirection would silently
' fail and the backend would never start).
EnsureFolder fso, dataDir
EnsureFolder fso, fso.BuildPath(dataDir, "runtime")
' Refresh the per-session runtime launch config with the values actually used so
' admin restart / quit-for-update / frontend relaunch keep working across logons.
WriteRuntimeLaunchConfig fso, fso.BuildPath(dataDir, "runtime\backend-launch.txt"), _
  WScript.ScriptFullName, backendDir, dataDir, pipePath

exePath = fso.BuildPath(backendDir, "llm_ime_backend.exe")
If Not fso.FileExists(exePath) Then
  WScript.Echo "Missing backend executable: " & exePath
  WScript.Quit 1
End If
modelDirPath = fso.BuildPath(backendDir, "model")
modelPath = fso.BuildPath(modelDirPath, "MNN-Pocket-0.3B-Instruct-Q4_1.gguf")
defaultModelName = ""
If fso.FileExists(fso.BuildPath(backendDir, "model-default.txt")) Then
  ' Trim() alone leaves a trailing LF (the stager writes name + "`n"), which breaks FileExists.
  defaultModelName = Replace(Replace(Replace(Trim(fso.OpenTextFile(fso.BuildPath(backendDir, "model-default.txt"), 1).ReadAll), vbCr, ""), vbLf, ""), vbTab, "")
End If
If Len(defaultModelName) > 0 And fso.FileExists(fso.BuildPath(modelDirPath, defaultModelName)) Then
  modelPath = fso.BuildPath(modelDirPath, defaultModelName)
ElseIf fso.FolderExists(modelDirPath) Then
  ' Same fallback as ScanModelCatalog: first .gguf sorted by file name (binary
  ' comparison, like std::string). A cpm5-only package has no MNN file at all.
  firstModelName = ""
  For Each modelFile In fso.GetFolder(modelDirPath).Files
    If LCase(Right(modelFile.Name, 5)) = ".gguf" Then
      If firstModelName = "" Or modelFile.Name < firstModelName Then firstModelName = modelFile.Name
    End If
  Next
  If Len(firstModelName) > 0 Then modelPath = fso.BuildPath(modelDirPath, firstModelName)
End If
assetsPath = fso.BuildPath(backendDir, "assets")
webPath = fso.BuildPath(backendDir, "web")
openvinoPath = fso.BuildPath(backendDir, "openvino")

Dim cudaDir, cudaEnvPath, pathPrefix
shell.CurrentDirectory = backendDir
pathPrefix = ""
cudaDir = fso.BuildPath(backendDir, "cuda")
If fso.FolderExists(cudaDir) Then
  pathPrefix = cudaDir & ";"
End If
If fso.FolderExists(openvinoPath) Then
  pathPrefix = pathPrefix & openvinoPath & ";"
End If
pathPrefix = pathPrefix & backendDir & ";"
shell.Environment("PROCESS").Item("PATH") = pathPrefix & shell.Environment("PROCESS").Item("PATH")
cudaEnvPath = shell.Environment("PROCESS").Item("CUDA_PATH")
If Len(cudaEnvPath) > 0 Then
  If fso.FolderExists(fso.BuildPath(cudaEnvPath, "bin")) Then
    shell.Environment("PROCESS").Item("PATH") = shell.Environment("PROCESS").Item("PATH") & ";" & fso.BuildPath(cudaEnvPath, "bin")
  End If
End If
shell.Environment("PROCESS").Item("LLM_IME_MODEL") = modelPath
shell.Environment("PROCESS").Item("LLM_IME_ASSETS") = assetsPath
shell.Environment("PROCESS").Item("LLM_IME_WEB_DIST") = webPath
shell.Environment("PROCESS").Item("LLM_IME_DATA_DIR") = dataDir
shell.Environment("PROCESS").Item("LLM_IME_PIPE") = pipePath
shell.Environment("PROCESS").Item("LLM_IME_DEVICE") = ""
LoadEnvFile fso, shell, fso.BuildPath(backendDir, "backend-launch.env")
' Per-session overrides (written by the admin page /api/settings device) win last.
LoadEnvFile fso, shell, fso.BuildPath(dataDir, "backend-launch.env")
' Legacy configs used LLM_IME_BACKEND=npu/igpu/... for the device; default is cpu.
If shell.Environment("PROCESS").Item("LLM_IME_DEVICE") = "" Then
  legacyDevice = LCase(shell.Environment("PROCESS").Item("LLM_IME_BACKEND"))
  If legacyDevice = "cpu" Or legacyDevice = "igpu" Or legacyDevice = "npu" Or _
     legacyDevice = "dgpu" Or legacyDevice = "cuda" Or legacyDevice = "gpu" Or _
     legacyDevice = "vulkan" Then
    shell.Environment("PROCESS").Item("LLM_IME_DEVICE") = legacyDevice
  End If
End If
If shell.Environment("PROCESS").Item("LLM_IME_DEVICE") = "" Then
  shell.Environment("PROCESS").Item("LLM_IME_DEVICE") = "cpu"
End If
' Packages ship without the NPU runtime (openvino_intel_npu_plugin.dll absent): a npu
' request (package or per-session env) maps to cpu so the backend starts and its normal
' backend-run log records the CPU device, instead of aborting with NPU unavailable.
If LCase(shell.Environment("PROCESS").Item("LLM_IME_DEVICE")) = "npu" Then
  If Not fso.FileExists(fso.BuildPath(openvinoPath, "openvino_intel_npu_plugin.dll")) Then
    shell.Environment("PROCESS").Item("LLM_IME_DEVICE") = "cpu"
  End If
End If
' OpenVINO kernel cache belongs in the per-user data dir, not next to the binaries.
cacheBase = shell.Environment("PROCESS").Item("LLM_IME_OV_CACHE")
If cacheBase = "" Then cacheBase = dataDir & "\ov-cache"
If shell.Environment("PROCESS").Item("GGML_OPENVINO_CACHE_DIR") = "" Then
  shell.Environment("PROCESS").Item("GGML_OPENVINO_CACHE_DIR") = cacheBase
End If
If shell.Environment("PROCESS").Item("GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR") = "" Then
  shell.Environment("PROCESS").Item("GGML_OPENVINO_COMPILED_MODEL_CACHE_DIR") = cacheBase & "\models"
End If
' Route backend stdout/stderr to a per-launch log in the data dir: the unique timestamped
' name keeps admin restart / quit-for-update respawn from contending with the previous
' launch's redirect handle (sharing violation); retention keeps the 5 newest old logs plus
' the current one (6 files steady state). Paths are quoted for
' spaces (the default C:\Program Files\llm-ime install and spaced user profiles).
q = Chr(34)
ts = Year(Now) & Pad2(Month(Now)) & Pad2(Day(Now)) & "_" & Pad2(Hour(Now)) & Pad2(Minute(Now)) & Pad2(Second(Now))
logPath = fso.BuildPath(dataDir, "backend-run-" & ts & ".log")
RetainLogs fso, dataDir, 5
command = "cmd.exe /d /s /c " & q & q & exePath & q & " > " & q & logPath & q & " 2>&1" & q
shell.Run command, 0, False

Function Pad2(n)
  Pad2 = Right("0" & n, 2)
End Function

Sub RetainLogs(fso, dirPath, keep)
  Dim folder, f, names, count, cap, i, j, tmp, keepFrom
  If Not fso.FolderExists(dirPath) Then Exit Sub
  Set folder = fso.GetFolder(dirPath)
  cap = 64
  ReDim names(cap)
  count = 0
  For Each f In folder.Files
    If Left(f.Name, 12) = "backend-run-" And Right(f.Name, 4) = ".log" Then
      If count > cap Then
        cap = cap * 2
        ReDim Preserve names(cap)
      End If
      names(count) = f.Name
      count = count + 1
    End If
  Next
  If count <= keep Then Exit Sub
  For i = 0 To count - 2
    For j = i + 1 To count - 1
      If names(j) < names(i) Then tmp = names(i) : names(i) = names(j) : names(j) = tmp
    Next
  Next
  keepFrom = count - keep
  For i = 0 To keepFrom - 1
    ' A log still held by a running backend (its cmd redirect handle) refuses deletion
    ' (err 70); skip locked files instead of aborting the launcher before shell.Run.
    On Error Resume Next
    fso.DeleteFile fso.BuildPath(dirPath, names(i)), True
    On Error GoTo 0
  Next
End Sub

Sub LoadEnvFile(fso, shell, envPath)
  Dim envFile, line, parts
  If Not fso.FileExists(envPath) Then Exit Sub
  Set envFile = fso.OpenTextFile(envPath, 1)
  Do Until envFile.AtEndOfStream
    line = Trim(envFile.ReadLine)
    If Len(line) > 0 And InStr(line, "=") > 1 Then
      parts = Split(line, "=", 2)
      shell.Environment("PROCESS").Item(parts(0)) = parts(1)
    End If
  Loop
  envFile.Close
End Sub

Function NormalizeSessionId(val)
  NormalizeSessionId = ""
  If IsNull(val) Or IsEmpty(val) Then Exit Function
  If IsNumeric(val) Then
    If CLng(val) >= 0 Then NormalizeSessionId = CStr(CLng(val))
  End If
End Function

Function GetCurrentSessionId()
  ' Resolve current Windows SessionId without spawning a child process first:
  ' 1) WMI Win32_Process matching this wscript.exe/cscript.exe script path & owner
  ' 2) WMI Win32_Process matching explorer.exe for the current user
  ' 3) Hidden PowerShell child reading (Get-Process -Id $PID).SessionId
  ' Returns "" when unavailable (launch-config values are then used unchanged).
  Dim wmi, net, currentUser, procs, proc, cmdLine, u, d, ownerRc
  Dim fullKey, nameKey, sid, fallbackSid, tempPath, command, sidText
  GetCurrentSessionId = ""
  currentUser = ""
  fullKey = LCase(WScript.ScriptFullName)
  nameKey = LCase(WScript.ScriptName)

  On Error Resume Next
  Set net = CreateObject("WScript.Network")
  If Err.Number = 0 Then currentUser = LCase(Trim(net.UserName))
  Err.Clear

  Set wmi = GetObject("winmgmts:{impersonationLevel=impersonate}!\\.\root\cimv2")
  If Err.Number = 0 And Not (wmi Is Nothing) Then
    Set procs = wmi.ExecQuery("SELECT ProcessId, SessionId, CommandLine FROM Win32_Process WHERE Name='wscript.exe' OR Name='cscript.exe'")
    If Err.Number = 0 Then
      fallbackSid = ""
      For Each proc In procs
        cmdLine = ""
        If Not IsNull(proc.CommandLine) Then cmdLine = LCase(CStr(proc.CommandLine))
        If InStr(cmdLine, fullKey) > 0 Or (Len(nameKey) > 0 And InStr(cmdLine, nameKey) > 0) Then
          sid = NormalizeSessionId(proc.SessionId)
          If Len(sid) > 0 Then
            u = "" : d = "" : ownerRc = -1
            ownerRc = proc.GetOwner(u, d)
            If Err.Number = 0 And ownerRc = 0 And Len(currentUser) > 0 Then
              If LCase(Trim(u)) = currentUser Then
                GetCurrentSessionId = sid
                On Error GoTo 0
                Exit Function
              End If
            Else
              Err.Clear
              If fallbackSid = "" Then fallbackSid = sid
            End If
          End If
        End If
      Next
      If Len(fallbackSid) > 0 Then
        GetCurrentSessionId = fallbackSid
        On Error GoTo 0
        Exit Function
      End If
    End If
    Err.Clear

    Set procs = wmi.ExecQuery("SELECT ProcessId, SessionId FROM Win32_Process WHERE Name='explorer.exe'")
    If Err.Number = 0 Then
      fallbackSid = ""
      For Each proc In procs
        sid = NormalizeSessionId(proc.SessionId)
        If Len(sid) > 0 Then
          u = "" : d = "" : ownerRc = -1
          ownerRc = proc.GetOwner(u, d)
          If Err.Number = 0 And ownerRc = 0 And Len(currentUser) > 0 Then
            If LCase(Trim(u)) = currentUser Then
              GetCurrentSessionId = sid
              On Error GoTo 0
              Exit Function
            End If
          Else
            Err.Clear
            If fallbackSid = "" And CLng(sid) > 0 Then fallbackSid = sid
          End If
        End If
      Next
      If Len(fallbackSid) > 0 Then
        GetCurrentSessionId = fallbackSid
        On Error GoTo 0
        Exit Function
      End If
    End If
    Err.Clear
  End If

  tempPath = fso.BuildPath(fso.GetSpecialFolder(2).Path, "llm-ime-sid-" & fso.GetTempName())
  command = "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command " & _
            Chr(34) & "(Get-Process -Id $PID).SessionId | Out-File -LiteralPath '" & tempPath & _
            "' -NoNewline -Encoding ascii" & Chr(34)
  shell.Run command, 0, True
  If fso.FileExists(tempPath) Then
    sidText = Trim(fso.OpenTextFile(tempPath, 1).ReadAll)
    fso.DeleteFile tempPath, True
    GetCurrentSessionId = NormalizeSessionId(sidText)
  End If
  On Error GoTo 0
End Function

Function RetargetSessionDir(path, sid)
  Dim re, normalized
  normalized = Replace(path, "/", "\")
  Set re = New RegExp
  re.Pattern = "^(.*\\llm-ime\\sessions\\)\d+$"
  re.IgnoreCase = True
  If re.Test(normalized) Then
    RetargetSessionDir = re.Replace(normalized, "$1" & sid)
  Else
    RetargetSessionDir = path
  End If
End Function

Function RetargetSessionPipe(pipe, sid)
  Dim re
  Set re = New RegExp
  re.Pattern = "^(\\\\\.\\pipe\\llm_ime_s)\d+$"
  re.IgnoreCase = True
  If re.Test(pipe) Then
    RetargetSessionPipe = re.Replace(pipe, "$1" & sid)
  Else
    RetargetSessionPipe = pipe
  End If
End Function

Sub EnsureFolder(fso, path)
  Dim parent
  If Len(path) = 0 Or fso.FolderExists(path) Then Exit Sub
  parent = fso.GetParentFolderName(path)
  If Len(parent) > 0 And Not fso.FolderExists(parent) Then EnsureFolder fso, parent
  fso.CreateFolder(path)
End Sub

Sub WriteRuntimeLaunchConfig(fso, path, scriptPath, workingDir, dataDirValue, pipeValue)
  Dim stream
  On Error Resume Next
  Set stream = fso.CreateTextFile(path, True, False)
  If Err.Number = 0 Then
    stream.WriteLine scriptPath
    stream.WriteLine workingDir
    stream.WriteLine "# llm-ime-installer"
    stream.WriteLine dataDirValue
    stream.WriteLine pipeValue
    stream.Close
  End If
  On Error GoTo 0
End Sub