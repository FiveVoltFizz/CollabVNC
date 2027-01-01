; CollabVNC for Windows: one installer for the desktop client, the server, or both.
;
; Built by installer\windows\build.ps1, which compiles both programs and passes
; their paths and the version in as defines:
;   makensis /DVERSION=0.0.4 /DVIVERSION=0.0.4.0 /DCHANNEL=alpha
;            /DCLIENT_EXE=... /DSERVER_EXE=... /DCLI_EXE=... /DWEBVIEW2_SETUP=...
;            /DOUTFILE=... collabvnc.nsi
;
; The installer is unsigned, per-user and needs no administrator rights: it
; installs to %LOCALAPPDATA%\Programs\CollabVNC with Start menu shortcuts and an
; entry in Settings > Apps. Running it again over an existing install starts
; with that install's parts ticked; unticking one removes it.

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh
!include Sections.nsh
!include nsDialogs.nsh
!include TextFunc.nsh

!ifndef VERSION | CLIENT_EXE | SERVER_EXE | TRAY_EXE | CLI_EXE | WEBVIEW2_SETUP | OUTFILE
  !error "Build this with installer\windows\build.ps1 (VERSION, CLIENT_EXE, SERVER_EXE, TRAY_EXE, CLI_EXE, WEBVIEW2_SETUP and OUTFILE must be defined)"
!endif
!ifndef VIVERSION
  !define VIVERSION "${VERSION}.0"
!endif
!ifdef CHANNEL
  !define DISPLAY_VERSION "${VERSION}-${CHANNEL}"
!else
  !define DISPLAY_VERSION "${VERSION}"
!endif

!define APP_NAME     "CollabVNC"
!define CLIENT_FILE  "CollabVNC.exe"
!define SERVER_FILE  "collabvnc-server.exe"
!define TRAY_FILE    "collabvnc-tray.exe"
; "Open at sign-in": the same Run value the tray icon's menu switches.
!define REG_RUN      "Software\Microsoft\Windows\CurrentVersion\Run"
!define RUN_VALUE    "CollabVNC Server"
!define SERVICE      "CollabVNCServer"
; The command-line tool (scripts, AI agents): installed with the server, in
; its own folder. Windows file names ignore case, so next to the client it
; would be the same file as CollabVNC.exe and replace it.
!define CLI_DIR      "bin"
!define CLI_FILE     "bin\collabvnc.exe"
!define REG_APP      "Software\CollabVNC"
!define REG_UNINST   "Software\Microsoft\Windows\CurrentVersion\Uninstall\CollabVNC"
!define SM_DIR       "$SMPROGRAMS\CollabVNC"
; The server's working folder: its chat / notes store and logs live here.
!define SERVER_DATA  "$LOCALAPPDATA\CollabVNC\Server"
; Where the client keeps its data: Tauri's app data folder (workspaces) and
; WebView2's profile (settings, the tour, your CollabNAME). Both are named after
; the bundle identifier in collabvnc-tauri\tauri.conf.json.
!define CLIENT_DATA_ROAMING "$APPDATA\com.collabvnc.app"
!define CLIENT_DATA_LOCAL   "$LOCALAPPDATA\com.collabvnc.app"
; The WebView2 runtime's EdgeUpdate client id (the same for every install).
!define WEBVIEW2_GUID "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Name "${APP_NAME}"
Caption "${APP_NAME} ${DISPLAY_VERSION} Setup"
BrandingText "${APP_NAME} ${DISPLAY_VERSION} - test build, unsigned"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\CollabVNC"
InstallDirRegKey HKCU "${REG_APP}" "InstallDir"

VIProductVersion "${VIVERSION}"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "ProductVersion" "${DISPLAY_VERSION}"
VIAddVersionKey "FileVersion" "${DISPLAY_VERSION}"
VIAddVersionKey "FileDescription" "${APP_NAME} Setup"
VIAddVersionKey "LegalCopyright" ""

; The server security page's choices (see "Server security" below).
Var SecDialog
Var ChkPw
Var Pw1
Var Pw2
Var ChkMcp
Var ChkCmd
Var WantPw
Var NewPw
Var WantMcp
Var WantCmd
Var HavePw
Var ServerArgs
Var TrayWasRunning

; ---------- Pages ----------
!define MUI_ICON   "..\..\collabvnc-tauri\icons\icon.ico"
!define MUI_UNICON "..\..\collabvnc-tauri\icons\icon.ico"
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_SMALLDESC

!define MUI_WELCOMEPAGE_TITLE "Install ${APP_NAME} ${DISPLAY_VERSION}"
!define MUI_WELCOMEPAGE_TEXT "This is a test build of CollabVNC for finding bugs and giving feedback. It isn't signed, which is why Windows warned you before it opened.$\r$\n$\r$\nOn the next page, choose what to install:$\r$\n$\r$\n  - the client, to view and control other computers$\r$\n  - the server, to share this computer's screen$\r$\n  - or both.$\r$\n$\r$\nNo administrator rights are needed, unless you tick the server's Full access."
!insertmacro MUI_PAGE_WELCOME

!define MUI_PAGE_HEADER_TEXT "Choose what to install"
!define MUI_PAGE_HEADER_SUBTEXT "The client, the server, or both."
!define MUI_COMPONENTSPAGE_TEXT_TOP "Tick the parts you want. If CollabVNC is already installed, its parts start ticked; untick one to remove it."
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE ComponentsLeave
!insertmacro MUI_PAGE_COMPONENTS

!insertmacro MUI_PAGE_DIRECTORY
; The server's password, AI agents and commands: only when installing the server.
Page custom SecurityShow SecurityLeave
!insertmacro MUI_PAGE_INSTFILES

!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "Start CollabVNC now"
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchInstalled
!define MUI_PAGE_CUSTOMFUNCTION_SHOW FinishShow
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

; ---------- Install types (the drop-down above the checkboxes) ----------
InstType "Client and server"   ; 1
InstType "Client only"         ; 2
InstType "Server only"         ; 3

; ---------- Helpers ----------

; Makes sure $R0 (a program in $INSTDIR) isn't running, so it can be replaced
; or removed: a running exe can't be opened for writing, which is the test.
; If it's running, it's closed: asked politely first (its window, as if the
; user closed it), then ended after 5 s. Only copies from $INSTDIR are
; touched. If it still can't be replaced (another user's copy, say), the
; user is asked to close it. $R1 is the name shown to the user; $R3 comes
; back 1 if it was running.
!macro WAIT_CLOSED UN
Function ${UN}WaitClosed
  StrCpy $R3 0
  ${IfNot} ${FileExists} "$INSTDIR\$R0"
    Return
  ${EndIf}
  ClearErrors
  FileOpen $0 "$INSTDIR\$R0" a
  ${IfNot} ${Errors}
    FileClose $0
    Return
  ${EndIf}
  StrCpy $R3 1
  DetailPrint "Closing $R1..."
  nsExec::ExecToStack `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$p = @(Get-Process | Where-Object { $$_.Path -eq '$INSTDIR\$R0' }); $$p | ForEach-Object { [void]$$_.CloseMainWindow() }; $$p | Wait-Process -Timeout 5 -ErrorAction SilentlyContinue; $$p | Where-Object { -not $$_.HasExited } | Stop-Process -Force -ErrorAction SilentlyContinue"`
  Pop $0
  Pop $0
  ${Do}
    ; Windows lets go of the file a moment after the process ends.
    StrCpy $1 0
    ${Do}
      ClearErrors
      FileOpen $0 "$INSTDIR\$R0" a
      ${IfNot} ${Errors}
        FileClose $0
        Return
      ${EndIf}
      Sleep 250
      IntOp $1 $1 + 1
    ${LoopUntil} $1 >= 12
    ${If} ${Cmd} `MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$R1 is still running and couldn't be closed.$\r$\n$\r$\nClose it (for the server: its icon in the notification area, then Quit), then click Retry." /SD IDCANCEL IDCANCEL`
      Abort
    ${EndIf}
  ${Loop}
FunctionEnd
!macroend
!insertmacro WAIT_CLOSED ""
!insertmacro WAIT_CLOSED "un."

!macro REMOVE_CLIENT
  Delete "$INSTDIR\${CLIENT_FILE}"
  Delete "${SM_DIR}\CollabVNC.lnk"
  Delete "$DESKTOP\CollabVNC.lnk"
!macroend
!macro REMOVE_SERVER
  Delete "$INSTDIR\${SERVER_FILE}"
  Delete "$INSTDIR\${TRAY_FILE}"
  DeleteRegValue HKCU "${REG_RUN}" "${RUN_VALUE}"
  Delete "$INSTDIR\${CLI_FILE}"
  RMDir "$INSTDIR\${CLI_DIR}"
  Delete "${SM_DIR}\CollabVNC Server - AI agents (MCP).lnk"
  Delete "${SM_DIR}\CollabVNC Server.lnk"
  Delete "$SMSTARTUP\CollabVNC Server.lnk"
!macroend

; ---------- Sections ----------

; Runs first: nothing about to be replaced or removed may still be running.
Section "-Prepare"
  SetShellVarContext current
  StrCpy $R0 "${CLIENT_FILE}"
  StrCpy $R1 "CollabVNC"
  Call WaitClosed
  StrCpy $R0 "${TRAY_FILE}"
  StrCpy $R1 "CollabVNC Server"
  Call WaitClosed
  StrCpy $TrayWasRunning $R3
  StrCpy $R0 "${SERVER_FILE}"
  StrCpy $R1 "CollabVNC Server"
  Call WaitClosed
  CreateDirectory "${SM_DIR}"
SectionEnd

SectionGroup /e "CollabVNC client" SecClientGroup
  Section "Client app" SecClient
    SectionIn 1 2
    SetOutPath "$INSTDIR"
    File "/oname=${CLIENT_FILE}" "${CLIENT_EXE}"
    CreateShortcut "${SM_DIR}\CollabVNC.lnk" "$INSTDIR\${CLIENT_FILE}"
    Call EnsureWebView2
  SectionEnd

  Section "Desktop shortcut" SecDesktop
    SectionIn 1 2
    CreateShortcut "$DESKTOP\CollabVNC.lnk" "$INSTDIR\${CLIENT_FILE}"
  SectionEnd
SectionGroupEnd

SectionGroup /e "CollabVNC server" SecServerGroup
  Section "Server" SecServer
    SectionIn 1 3
    SetOutPath "$INSTDIR"
    File "/oname=${SERVER_FILE}" "${SERVER_EXE}"
    File "/oname=${TRAY_FILE}" "${TRAY_EXE}"
    CreateDirectory "$INSTDIR\${CLI_DIR}"
    File "/oname=${CLI_FILE}" "${CLI_EXE}"
    CreateDirectory "${SERVER_DATA}"
    Call ApplySecurity
    ; The shortcut opens the icon in the notification area, which runs the
    ; server. It starts in the data folder (CreateShortcut takes the current
    ; SetOutPath as the working directory), and names it too, so the store and
    ; any logs stay out of the program folder.
    SetOutPath "${SERVER_DATA}"
    CreateShortcut "${SM_DIR}\CollabVNC Server.lnk" "$INSTDIR\${TRAY_FILE}" "$ServerArgs" "$INSTDIR\${TRAY_FILE}" 0 SW_SHOWNORMAL "" "Share this computer's screen with CollabVNC"
    SetOutPath "$INSTDIR"
    ; Earlier versions started the server itself at sign-in, from here.
    Delete "$SMSTARTUP\CollabVNC Server.lnk"
  SectionEnd

  Section /o "Open at sign-in" SecStartup
    WriteRegStr HKCU "${REG_RUN}" "${RUN_VALUE}" '"$INSTDIR\${TRAY_FILE}" $ServerArgs'
  SectionEnd

  ; The one part that needs administrator rights: Windows asks (UAC) here,
  ; only if it's ticked. The tray icon's menu switches it later too.
  Section /o "Full access (lock screen, Ctrl+Alt+Del)" SecFull
    DetailPrint "Turning on full access (Windows asks for permission)..."
    ExecShellWait "runas" "$INSTDIR\${SERVER_FILE}" "--install-service $ServerArgs" SW_HIDE
    Call ServiceInstalled
    Pop $0
    ${If} $0 != 1
      MessageBox MB_ICONINFORMATION "Full access wasn't turned on (Windows didn't give permission, or it failed). Turn it on later from the CollabVNC Server icon in the notification area." /SD IDOK
    ${EndIf}
  SectionEnd
SectionGroupEnd

; Runs last: removes parts that were unticked, then registers the install.
Section "-Finish"
  ${IfNot} ${SectionIsSelected} ${SecClient}
    !insertmacro REMOVE_CLIENT
  ${EndIf}
  ${IfNot} ${SectionIsSelected} ${SecDesktop}
    Delete "$DESKTOP\CollabVNC.lnk"
  ${EndIf}
  ${IfNot} ${SectionIsSelected} ${SecServer}
    !insertmacro REMOVE_SERVER
  ${EndIf}
  ${IfNot} ${SectionIsSelected} ${SecStartup}
    DeleteRegValue HKCU "${REG_RUN}" "${RUN_VALUE}"
  ${EndIf}
  ; Full access unticked while it's on: turn it off (Windows asks).
  ${IfNot} ${SectionIsSelected} ${SecFull}
    Call ServiceInstalled
    Pop $0
    ${If} $0 == 1
      DetailPrint "Turning off full access (Windows asks for permission)..."
      ExecShellWait "runas" "$INSTDIR\${SERVER_FILE}" "--uninstall-service" SW_HIDE
    ${EndIf}
  ${EndIf}

  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "${SM_DIR}\Uninstall CollabVNC.lnk" "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${REG_APP}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${REG_APP}" "Version" "${DISPLAY_VERSION}"

  ; Settings > Apps > Installed apps
  WriteRegStr   HKCU "${REG_UNINST}" "DisplayName" "${APP_NAME}"
  WriteRegStr   HKCU "${REG_UNINST}" "DisplayVersion" "${DISPLAY_VERSION}"
  WriteRegStr   HKCU "${REG_UNINST}" "Publisher" "CollabVNC"
  WriteRegStr   HKCU "${REG_UNINST}" "URLInfoAbout" "https://github.com/FiveVoltFizz/CollabVNC"
  WriteRegStr   HKCU "${REG_UNINST}" "InstallLocation" "$INSTDIR"
  WriteRegStr   HKCU "${REG_UNINST}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr   HKCU "${REG_UNINST}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  ${If} ${FileExists} "$INSTDIR\${CLIENT_FILE}"
    WriteRegStr HKCU "${REG_UNINST}" "DisplayIcon" "$INSTDIR\${CLIENT_FILE}"
  ${Else}
    WriteRegStr HKCU "${REG_UNINST}" "DisplayIcon" "$INSTDIR\${SERVER_FILE}"
  ${EndIf}
  WriteRegDWORD HKCU "${REG_UNINST}" "NoModify" 1
  WriteRegDWORD HKCU "${REG_UNINST}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${REG_UNINST}" "EstimatedSize" "$0"

  ; The server's icon was running before the update: open the new one, so
  ; sharing carries on (as it was: on or off). From the data folder, like
  ; its shortcut.
  ${If} $TrayWasRunning == 1
  ${AndIf} ${SectionIsSelected} ${SecServer}
    SetOutPath "${SERVER_DATA}"
    Exec '"$INSTDIR\${TRAY_FILE}" $ServerArgs'
    SetOutPath "$INSTDIR"
  ${EndIf}
SectionEnd

; ---------- Descriptions (shown under the checkboxes) ----------
!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecClientGroup} "The desktop app for viewing and controlling other computers."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecClient} "The desktop app for viewing and controlling other computers, alone or together. Installs Microsoft's WebView2 runtime too if this PC doesn't have it."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "A CollabVNC shortcut on the desktop."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecServerGroup} "Shares this computer's screen, with chat, notes and drawing for everyone connected."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecServer} "Shares this computer's screen (ports 5900-5902, sound offered on 5903 (viewers turn it on; --no-audio to stop offering it), browser client on 8080). Its icon in the notification area switches sharing on and off. Windows Firewall asks to allow it the first time. Includes the collabvnc command-line tool. The next pages offer a password, AI agents and commands."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecStartup} "Opens the CollabVNC Server icon, and shares if sharing was on, every time you sign in to Windows."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecFull} "Lets viewers use the lock screen, Ctrl+Alt+Del, the sign-in screen and administrator (UAC) prompts. Runs the server as a Windows service with full rights on this computer (so do commands, terminals and file transfer, where allowed). Needs administrator rights: Windows asks."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; ---------- Server security (a page of its own) ----------
; All off unless turned on here. Running the installer again starts with the
; current choices, and an empty password keeps the current one.


Function SecurityShow
  ${IfNot} ${SectionIsSelected} ${SecServer}
    Abort  ; no server, nothing to ask
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "Server security" "Who can connect to this computer, and what they can do. Everything here starts off."
  nsDialogs::Create 1018
  Pop $SecDialog
  ${If} $SecDialog == error
    Abort
  ${EndIf}

  StrCpy $HavePw 0
  ${If} ${FileExists} "${SERVER_DATA}\login.json"
    StrCpy $HavePw 1
  ${EndIf}

  ${NSD_CreateCheckbox} 0 0 100% 12u "&Require a password to view or control this computer"
  Pop $ChkPw
  ${NSD_OnClick} $ChkPw SecurityToggle
  ${If} $HavePw == 1
    ${NSD_CreateLabel} 12u 14u 100% 10u "A password is set. Leave these empty to keep it."
  ${Else}
    ${NSD_CreateLabel} 12u 14u 100% 10u "Everyone connecting is asked for it once. It's never stored, only a key made from it."
  ${EndIf}
  Pop $0
  ${NSD_CreateLabel} 12u 28u 50u 10u "Password:"
  Pop $0
  ${NSD_CreatePassword} 64u 26u 140u 12u ""
  Pop $Pw1
  ${NSD_CreateLabel} 12u 44u 50u 10u "Again:"
  Pop $0
  ${NSD_CreatePassword} 64u 42u 140u 12u ""
  Pop $Pw2

  ${NSD_CreateCheckbox} 0 66u 100% 12u "Let &AI agents connect (MCP, at http://this-computer:8080/mcp)"
  Pop $ChkMcp
  ${NSD_CreateLabel} 12u 80u 100% 18u "For Claude and other agents: they connect straight to the server, with the password above if it's set. The Start menu gets a page with how to connect."
  Pop $0

  ${NSD_CreateCheckbox} 0 102u 100% 12u "Allow &commands and terminals on this computer"
  Pop $ChkCmd
  ${NSD_CreateLabel} 12u 116u 100% 18u "Run as you, with your rights, for people and agents who log in with the password (so it needs one). Every command is logged."
  Pop $0

  ; The current choices, on a reinstall.
  ${If} $HavePw == 1
    ${NSD_Check} $ChkPw
  ${EndIf}
  ReadRegDWORD $0 HKCU "${REG_APP}" "ServerMcp"
  ${If} $0 == 1
    ${NSD_Check} $ChkMcp
  ${EndIf}
  ReadRegDWORD $0 HKCU "${REG_APP}" "ServerCommands"
  ${If} $0 == 1
    ${NSD_Check} $ChkCmd
  ${EndIf}
  Push 0
  Call SecurityToggle
  nsDialogs::Show
FunctionEnd

; The password boxes only while the box above them is ticked.
Function SecurityToggle
  Pop $0 ; the clicked control, when called as a click handler
  ${NSD_GetState} $ChkPw $0
  ${If} $0 == ${BST_CHECKED}
    EnableWindow $Pw1 1
    EnableWindow $Pw2 1
  ${Else}
    EnableWindow $Pw1 0
    EnableWindow $Pw2 0
  ${EndIf}
FunctionEnd

Function SecurityLeave
  ${NSD_GetState} $ChkPw $WantPw
  ${NSD_GetState} $ChkMcp $WantMcp
  ${NSD_GetState} $ChkCmd $WantCmd
  ${NSD_GetText} $Pw1 $NewPw
  ${NSD_GetText} $Pw2 $1
  ${If} $WantPw == ${BST_CHECKED}
    ${If} $NewPw != $1
      MessageBox MB_ICONEXCLAMATION "The two passwords are different."
      Abort
    ${EndIf}
    ${If} $NewPw == ""
    ${AndIf} $HavePw != 1
      MessageBox MB_ICONEXCLAMATION "Type the password, or untick the box."
      Abort
    ${EndIf}
    ${If} $NewPw != ""
      StrLen $0 $NewPw
      ${If} $0 < 4
        MessageBox MB_ICONEXCLAMATION "The password must be at least 4 characters."
        Abort
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ${If} $WantCmd == ${BST_CHECKED}
  ${AndIf} $WantPw != ${BST_CHECKED}
    MessageBox MB_ICONEXCLAMATION "Commands need a password: people and AI agents both log in with it to run them."
    Abort
  ${EndIf}
FunctionEnd

; Runs in the Server section: set or clear the password, write how AI agents
; connect, and put together the server's command line for its shortcuts.
Function ApplySecurity
  StrCpy $ServerArgs '--data-dir "${SERVER_DATA}"'
  ${If} $WantPw == ${BST_CHECKED}
    ${If} $NewPw != ""
      DetailPrint "Setting the server's password..."
      ; Through the environment, so it never appears on a command line.
      System::Call 'Kernel32::SetEnvironmentVariable(t "COLLABVNC_PASSWORD", t "$NewPw")'
      nsExec::ExecToLog '"$INSTDIR\${SERVER_FILE}" --data-dir "${SERVER_DATA}" --set-password'
      Pop $0
      System::Call 'Kernel32::SetEnvironmentVariable(t "COLLABVNC_PASSWORD", p 0)'
      StrCpy $NewPw ""
      ${If} $0 != 0
        MessageBox MB_ICONEXCLAMATION "The password couldn't be set (error $0). Set it later with:$\r$\n$\r$\ncollabvnc-server --data-dir $\"${SERVER_DATA}$\" --set-password" /SD IDOK
      ${EndIf}
    ${EndIf}
  ${ElseIf} ${FileExists} "${SERVER_DATA}\login.json"
    DetailPrint "Removing the server's password..."
    nsExec::ExecToLog '"$INSTDIR\${SERVER_FILE}" --data-dir "${SERVER_DATA}" --clear-password'
    Pop $0
  ${EndIf}

  ${If} $WantMcp == ${BST_CHECKED}
    StrCpy $ServerArgs '$ServerArgs --mcp'
    WriteRegDWORD HKCU "${REG_APP}" "ServerMcp" 1
    ; How to connect an agent, a click away in the Start menu. Agents need
    ; what people need: the server's password if it has one, else nothing.
    FileOpen $2 "${SERVER_DATA}\AI agents (MCP).txt" w
    FileWrite $2 "Connect an AI agent to this computer's CollabVNC server$\r$\n$\r$\n"
    FileWrite $2 "Address: http://<this computer's name or IP>:8080/mcp$\r$\n$\r$\n"
    ${If} $WantPw == ${BST_CHECKED}
      FileWrite $2 "This server has a password: agents send it in the header$\r$\n"
      FileWrite $2 "  Authorization: Bearer <the server's password>$\r$\n$\r$\n"
      FileWrite $2 "Claude Code:$\r$\n"
      FileWrite $2 "  claude mcp add --transport http collabvnc http://<this computer>:8080/mcp --header $\"Authorization: Bearer <password>$\"$\r$\n$\r$\n"
      FileWrite $2 "The password travels unencrypted to this address, so use it on a network you trust$\r$\n"
      FileWrite $2 "or over a VPN.$\r$\n"
    ${Else}
      FileWrite $2 "This server has no password, so agents need none: anyone who can reach this$\r$\n"
      FileWrite $2 "computer can use the agent tools (but not commands, which need a password).$\r$\n$\r$\n"
      FileWrite $2 "Claude Code:$\r$\n"
      FileWrite $2 "  claude mcp add --transport http collabvnc http://<this computer>:8080/mcp$\r$\n"
    ${EndIf}
    FileClose $2
    CreateShortcut "${SM_DIR}\CollabVNC Server - AI agents (MCP).lnk" "${SERVER_DATA}\AI agents (MCP).txt"
  ${Else}
    WriteRegDWORD HKCU "${REG_APP}" "ServerMcp" 0
    Delete "${SM_DIR}\CollabVNC Server - AI agents (MCP).lnk"
    Delete "${SERVER_DATA}\AI agents (MCP).txt"
  ${EndIf}

  ${If} $WantCmd == ${BST_CHECKED}
    StrCpy $ServerArgs '$ServerArgs --allow-commands'
    WriteRegDWORD HKCU "${REG_APP}" "ServerCommands" 1
  ${Else}
    WriteRegDWORD HKCU "${REG_APP}" "ServerCommands" 0
  ${EndIf}
FunctionEnd

; ---------- Callbacks ----------

; Each part's last ticked state (see .onSelChange).
Var ClientWas
Var ServerWas
!macro TIE_EXTRA PART EXTRA WAS
  ${If} ${SectionIsSelected} ${EXTRA}
  ${AndIfNot} ${SectionIsSelected} ${PART}
    ${If} ${WAS} == 1
      !insertmacro UnselectSection ${EXTRA}   ; the part was just unticked
    ${Else}
      !insertmacro SelectSection ${PART}      ; the extra was just ticked
    ${EndIf}
  ${EndIf}
!macroend
!macro REMEMBER_PARTS
  StrCpy $ClientWas 0
  StrCpy $ServerWas 0
  ${If} ${SectionIsSelected} ${SecClient}
    StrCpy $ClientWas 1
  ${EndIf}
  ${If} ${SectionIsSelected} ${SecServer}
    StrCpy $ServerWas 1
  ${EndIf}
!macroend

Function .onInit
  SetShellVarContext current
  ; The server's current security, kept as it is unless the security page
  ; changes it (a silent install never shows that page).
  StrCpy $WantPw 0
  ${If} ${FileExists} "${SERVER_DATA}\login.json"
    StrCpy $WantPw 1
  ${EndIf}
  ReadRegDWORD $WantMcp HKCU "${REG_APP}" "ServerMcp"
  ${If} $WantMcp != 1
    StrCpy $WantMcp 0
  ${EndIf}
  ReadRegDWORD $WantCmd HKCU "${REG_APP}" "ServerCommands"
  ${If} $WantCmd != 1
    StrCpy $WantCmd 0
  ${EndIf}
  ; An existing install: start with its parts ticked and nothing else.
  ReadRegStr $0 HKCU "${REG_APP}" "InstallDir"
  ${If} $0 != ""
  ${AndIf} ${FileExists} "$0\uninstall.exe"
    ${IfNot} ${FileExists} "$0\${CLIENT_FILE}"
      !insertmacro UnselectSection ${SecClient}
      !insertmacro UnselectSection ${SecDesktop}
    ${EndIf}
    ${IfNot} ${FileExists} "$DESKTOP\CollabVNC.lnk"
      !insertmacro UnselectSection ${SecDesktop}
    ${EndIf}
    ${IfNot} ${FileExists} "$0\${SERVER_FILE}"
      !insertmacro UnselectSection ${SecServer}
    ${EndIf}
    ReadRegStr $1 HKCU "${REG_RUN}" "${RUN_VALUE}"
    ${If} $1 != ""
    ${OrIf} ${FileExists} "$SMSTARTUP\CollabVNC Server.lnk"
      !insertmacro SelectSection ${SecStartup}
    ${EndIf}
  ${EndIf}
  ; Full access on already, whoever set it up (a copy that wasn't installed
  ; from here can too): keep it, with the server it needs. Left unticked, the
  ; last section would remove the service, and this PC would stop sharing.
  Call ServiceInstalled
  Pop $1
  ${If} $1 == 1
    !insertmacro SelectSection ${SecServer}
    !insertmacro SelectSection ${SecFull}
  ${EndIf}
  !insertmacro REMEMBER_PARTS
FunctionEnd

; Extras only make sense with the part they belong to: ticking one ticks its
; part, unticking a part unticks its extras. NSIS doesn't say which box
; changed, so each part's last state is kept to tell the two apart.
Function .onSelChange
  !insertmacro TIE_EXTRA ${SecClient} ${SecDesktop} $ClientWas
  !insertmacro TIE_EXTRA ${SecServer} ${SecStartup} $ServerWas
  !insertmacro TIE_EXTRA ${SecServer} ${SecFull} $ServerWas
  !insertmacro REMEMBER_PARTS
FunctionEnd

; Pushes 1 if the full-access service is installed, else 0.
!macro SERVICE_INSTALLED UN
Function ${UN}ServiceInstalled
  nsExec::ExecToStack 'sc.exe query ${SERVICE}'
  Pop $0
  Pop $1
  ${If} $0 == 0
    Push 1
  ${Else}
    Push 0
  ${EndIf}
FunctionEnd
!macroend
!insertmacro SERVICE_INSTALLED ""
!insertmacro SERVICE_INSTALLED "un."

Function ComponentsLeave
  ${IfNot} ${SectionIsSelected} ${SecClient}
  ${AndIfNot} ${SectionIsSelected} ${SecServer}
    ${If} ${FileExists} "$INSTDIR\uninstall.exe"
      MessageBox MB_ICONINFORMATION "Tick the client, the server or both.$\r$\n$\r$\nTo remove CollabVNC completely, use Settings > Apps, or Uninstall CollabVNC in the Start menu."
    ${Else}
      MessageBox MB_ICONINFORMATION "Tick the client, the server or both."
    ${EndIf}
    Abort
  ${EndIf}
FunctionEnd

; The client needs Microsoft's WebView2 runtime. Windows 11 and up-to-date
; Windows 10 already have it; otherwise the bundled bootstrapper (a 2 MB stub,
; signed by Microsoft) downloads and installs it.
Function EnsureWebView2
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WEBVIEW2_GUID}" "pv"
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    ReadRegStr $0 HKCU "Software\Microsoft\EdgeUpdate\Clients\${WEBVIEW2_GUID}" "pv"
  ${EndIf}
  ${If} $0 != ""
  ${AndIf} $0 != "0.0.0.0"
    DetailPrint "WebView2 runtime $0 is installed."
    Return
  ${EndIf}
  DetailPrint "Installing the Microsoft WebView2 runtime..."
  InitPluginsDir
  File "/oname=$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" "${WEBVIEW2_SETUP}"
  ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" /silent /install' $1
  ${If} $1 != 0
    MessageBox MB_ICONEXCLAMATION "The WebView2 runtime didn't install (error $1). CollabVNC needs it to run.$\r$\n$\r$\nInstall it from https://developer.microsoft.com/microsoft-edge/webview2/ and then start CollabVNC." /SD IDOK
  ${EndIf}
FunctionEnd

; The finish page offers to start the client, or the server if that's all that
; was installed.
Function FinishShow
  ${IfNot} ${SectionIsSelected} ${SecClient}
    SendMessage $mui.FinishPage.Run ${WM_SETTEXT} 0 "STR:Start the CollabVNC server now"
  ${EndIf}
FunctionEnd

Function LaunchInstalled
  ${If} ${SectionIsSelected} ${SecClient}
    Exec '"$INSTDIR\${CLIENT_FILE}"'
  ${Else}
    ; Through the shortcut, for its working folder and --data-dir.
    ExecShell "" "${SM_DIR}\CollabVNC Server.lnk"
  ${EndIf}
FunctionEnd

; ---------- Uninstaller ----------

Function un.onInit
  SetShellVarContext current
FunctionEnd

Section "Uninstall"
  StrCpy $R0 "${CLIENT_FILE}"
  StrCpy $R1 "CollabVNC"
  Call un.WaitClosed
  StrCpy $R0 "${TRAY_FILE}"
  StrCpy $R1 "CollabVNC Server"
  Call un.WaitClosed
  StrCpy $R0 "${SERVER_FILE}"
  StrCpy $R1 "CollabVNC Server"
  Call un.WaitClosed
  ; Full access: remove the service first (Windows asks).
  Call un.ServiceInstalled
  Pop $0
  ${If} $0 == 1
    ExecShellWait "runas" "$INSTDIR\${SERVER_FILE}" "--uninstall-service" SW_HIDE
  ${EndIf}

  !insertmacro REMOVE_CLIENT
  !insertmacro REMOVE_SERVER
  Delete "${SM_DIR}\Uninstall CollabVNC.lnk"
  RMDir "${SM_DIR}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${REG_UNINST}"
  DeleteRegKey HKCU "${REG_APP}"

  ; Settings and data stay unless the user asks (a silent uninstall keeps them).
  ${IfNot} ${Silent}
    ${If} ${Cmd} `MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "Also delete your CollabVNC settings and data?$\r$\n$\r$\nThat's your workspaces and saved connections, and the server's chat and notes. Choose No to keep them for a later install." IDYES`
      RMDir /r "${CLIENT_DATA_ROAMING}"
      RMDir /r "${CLIENT_DATA_LOCAL}"
      RMDir /r "${SERVER_DATA}"
      RMDir "$LOCALAPPDATA\CollabVNC"
    ${EndIf}
  ${EndIf}
SectionEnd
