; DukkanGames Launcher v3 — Tauri v2 NSIS Installer Hooks
; Included by Tauri's bundler via bundle.windows.nsis.installerHooks.
; UTF-8 with BOM is required by Unicode NSIS for Arabic UI strings.

!ifndef DUKKAN_HOOKS_INCLUDED
!define DUKKAN_HOOKS_INCLUDED

!define /ifndef NSIS_MAX_STRLEN 1024
!define /ifndef SLGP_RAWPATH 4
!define /ifndef SYNCHRONIZE 0x00100000

Var DukkanWaitPid
Var DukkanMigrateFrom
Var DukkanLaunchArgs
Var DukkanLnkTarget
Var DukkanLnkIcon
Var DukkanShouldRewrite
Var DukkanExpandOk
Var DukkanLastChar
Var DukkanScanIdx
Var DukkanScanLen
Var DukkanScanCh
Var DukkanInPct
Var DukkanPctLen

!macro DukkanCheckUnexpandedEnv targetVar okVar
  StrCpy ${okVar} 1
  StrLen $DukkanScanLen ${targetVar}
  StrCpy $DukkanScanIdx 0
  StrCpy $DukkanInPct 0
  StrCpy $DukkanPctLen 0
  ${DoWhile} $DukkanScanIdx < $DukkanScanLen
    StrCpy $DukkanScanCh ${targetVar} 1 $DukkanScanIdx
    ${If} $DukkanScanCh == "%"
      ${If} $DukkanInPct = 1
      ${AndIf} $DukkanPctLen > 0
        StrCpy ${okVar} 0
        ${ExitDo}
      ${Else}
        StrCpy $DukkanInPct 1
        StrCpy $DukkanPctLen 0
      ${EndIf}
    ${ElseIf} $DukkanInPct = 1
      ${If} $DukkanScanCh == "\"
      ${OrIf} $DukkanScanCh == "/"
      ${OrIf} $DukkanScanCh == " "
      ${OrIf} $DukkanScanCh == "$\t"
      ${OrIf} $DukkanScanCh == "$\r"
      ${OrIf} $DukkanScanCh == "$\n"
        StrCpy $DukkanInPct 0
        StrCpy $DukkanPctLen 0
      ${Else}
        IntOp $DukkanPctLen $DukkanPctLen + 1
      ${EndIf}
    ${EndIf}
    IntOp $DukkanScanIdx $DukkanScanIdx + 1
  ${Loop}
!macroend

!macro DukkanEnsureGtaShortcut lnkPath createIfMissing
  StrCpy $DukkanLnkIcon "$INSTDIR\${MAINBINARYNAME}.exe"
  ${If} ${FileExists} "$INSTDIR\game-icon.ico"
    StrCpy $DukkanLnkIcon "$INSTDIR\game-icon.ico"
  ${EndIf}
  ${If} ${FileExists} "${lnkPath}"
    StrCpy $DukkanLnkTarget ""
    StrCpy $DukkanShouldRewrite 0
    !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
    ${If} $0 P<> 0
      ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
      ${If} $1 P<> 0
        ${IPersistFile::Load} $1 '("${lnkPath}",0).r3'
        ${If} $3 = 0
          ${IShellLink::GetPath} $0 '(.r2,${NSIS_MAX_STRLEN},0,${SLGP_RAWPATH}).r4'
          ${If} $4 = 0
            StrCpy $DukkanLnkTarget $2
          ${EndIf}
        ${EndIf}
        ${IUnknown::Release} $1 ""
      ${EndIf}
      ${IUnknown::Release} $0 ""
    ${EndIf}
    ${If} $DukkanLnkTarget == ""
      StrCpy $DukkanShouldRewrite 1
    ${Else}
      StrCpy $DukkanExpandOk 1
      StrCpy $2 $DukkanLnkTarget
      System::Call 'kernel32::ExpandEnvironmentStringsW(t r2, t .r5, i ${NSIS_MAX_STRLEN}) i.r6'
      ${If} $6 > 0
      ${AndIf} $6 <= ${NSIS_MAX_STRLEN}
        StrCpy $DukkanLnkTarget $5
        ; ExpandEnvironmentStringsW leaves undefined %VAR% tokens intact and still returns > 0.
        !insertmacro DukkanCheckUnexpandedEnv $DukkanLnkTarget $DukkanExpandOk
      ${Else}
        ${StrLoc} $3 $DukkanLnkTarget "%" ">"
        ${If} $3 != ""
          ; Avoid falsely rewriting a valid custom env-var shortcut when expansion fails/overflows.
          StrCpy $DukkanExpandOk 0
        ${EndIf}
      ${EndIf}
      ${StrLoc} $3 $DukkanLnkTarget "DukkanGamesPort.exe" ">"
      ${If} $3 != ""
        StrCpy $DukkanShouldRewrite 1
      ${EndIf}
      ${If} $DukkanShouldRewrite = 0
        ${StrLoc} $3 $DukkanLnkTarget "larp-launcher.exe" ">"
        ${If} $3 != ""
          StrCpy $DukkanShouldRewrite 1
        ${EndIf}
      ${EndIf}
      ${If} $DukkanShouldRewrite = 0
        ${StrLoc} $3 $DukkanLnkTarget "DukkanPort.exe" ">"
        ${If} $3 != ""
          StrCpy $DukkanShouldRewrite 1
        ${EndIf}
      ${EndIf}
      ${If} $DukkanShouldRewrite = 0
        ; Also refresh older v3 DukkanGamesLauncher.exe shortcuts (custom install moves or older icon paths).
        ${StrLoc} $3 $DukkanLnkTarget "DukkanGamesLauncher.exe" ">"
        ${If} $3 != ""
          StrCpy $DukkanShouldRewrite 1
        ${EndIf}
      ${EndIf}
      ${If} $DukkanShouldRewrite = 0
      ${AndIf} $DukkanExpandOk = 1
      ${AndIfNot} ${FileExists} "$DukkanLnkTarget"
        StrCpy $DukkanShouldRewrite 1
      ${EndIf}
    ${EndIf}
    ${If} $DukkanShouldRewrite = 1
      SetOutPath "$INSTDIR"
      CreateShortCut "${lnkPath}" "$INSTDIR\${MAINBINARYNAME}.exe" "--quick-play" "$DukkanLnkIcon" 0 "" "" "Grand Theft Auto VI"
    ${EndIf}
  ${ElseIf} ${createIfMissing} = 1
    SetOutPath "$INSTDIR"
    CreateShortCut "${lnkPath}" "$INSTDIR\${MAINBINARYNAME}.exe" "--quick-play" "$DukkanLnkIcon" 0 "" "" "Grand Theft Auto VI"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  ; Wait up to 15s for the launching bridge/updater PID passed via /WAITPID.
  ClearErrors
  ${GetOptions} $InstallerArgs "/WAITPID" $DukkanWaitPid
  ${IfNot} ${Errors}
  ${AndIf} $DukkanWaitPid != ""
    System::Call 'kernel32::OpenProcess(i ${SYNCHRONIZE}, i 0, i $DukkanWaitPid) p.r0'
    ${If} $0 P<> 0
      System::Call 'kernel32::WaitForSingleObject(p r0, i 15000) i.r1'
      System::Call 'kernel32::CloseHandle(p r0)'
    ${EndIf}
  ${EndIf}

  ; Close legacy bridge launcher UI if still running.
  nsis_tauri_utils::FindProcessCurrentUser "DukkanGamesPort.exe"
  Pop $0
  ${If} $0 = 0
    nsis_tauri_utils::KillProcessCurrentUser "DukkanGamesPort.exe"
    Sleep 500
  ${EndIf}

  ; Never force-kill a live GTA VI game process — abort cleanly instead.
  nsis_tauri_utils::FindProcessCurrentUser "DukkanGamesEngine.exe"
  Pop $0
  ${If} $0 = 0
    ${If} ${Silent}
      !insertmacro WriteErrorToConsole "DukkanGamesEngine.exe is running. Close GTA VI before installing.$\n"
      Abort
    ${Else}
      ${If} $LANGUAGE == 1025
        MessageBox MB_ICONSTOP|MB_OK "لعبة GTA VI قيد التشغيل حالياً. يرجى إغلاق اللعبة ثم إعادة المحاولة."
      ${Else}
        MessageBox MB_ICONSTOP|MB_OK "GTA VI is currently running. Please close the game and try again."
      ${EndIf}
      Abort
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Always create the single Desktop shortcut ("DukkanGames Launcher.lnk") for
  ; both interactive and silent (/S) installs, and remove Tauri's unspaced duplicate.
  SetOutPath "$INSTDIR"
  CreateShortCut "$DESKTOP\DukkanGames Launcher.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
  Delete "$DESKTOP\DukkanGamesLauncher.lnk"

  ; Ensure Grand Theft Auto VI Quick-Play shortcuts exist on Desktop and Start Menu
  ; (and repair empty, broken, or legacy port targets while preserving custom user links).
  CreateDirectory "$SMPROGRAMS\Dukkan Games"
  !insertmacro DukkanEnsureGtaShortcut "$DESKTOP\Grand Theft Auto VI.lnk" 1
  !insertmacro DukkanEnsureGtaShortcut "$SMPROGRAMS\Dukkan Games\Grand Theft Auto VI.lnk" 1
  !insertmacro DukkanEnsureGtaShortcut "$SMPROGRAMS\Grand Theft Auto VI.lnk" 0

  ; Clean up legacy v1/v2 Desktop and Start Menu shortcuts if present.
  Delete "$DESKTOP\Dukkan Port.lnk"
  Delete "$DESKTOP\DukkanGames Port.lnk"
  Delete "$SMPROGRAMS\Dukkan Port.lnk"
  Delete "$SMPROGRAMS\DukkanGames Port.lnk"
  Delete "$SMPROGRAMS\Dukkan Port\*.lnk"
  Delete "$SMPROGRAMS\DukkanGames Port\*.lnk"
  RMDir "$SMPROGRAMS\Dukkan Port"
  RMDir "$SMPROGRAMS\DukkanGames Port"

  ; Silent (/S) bridge upgrade or in-app self-update: relaunch the launcher de-elevated.
  ${If} ${Silent}
    StrCpy $DukkanMigrateFrom ""
    ClearErrors
    ${GetOptions} $InstallerArgs "/MIGRATEFROM" $DukkanMigrateFrom
    ${If} ${FileExists} "$TEMP\dukkangames-launcher-update\relaunch.flag"
      Delete "$TEMP\dukkangames-launcher-update\relaunch.flag"
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
    ${ElseIf} $DukkanMigrateFrom != ""
      ; Trim trailing slash(es) on non-root paths so \" cannot escape the closing quote.
      ${Do}
        StrLen $6 $DukkanMigrateFrom
        ${If} $6 <= 3
          ${ExitDo}
        ${EndIf}
        StrCpy $DukkanLastChar $DukkanMigrateFrom 1 -1
        ${If} $DukkanLastChar == "\"
        ${OrIf} $DukkanLastChar == "/"
          StrCpy $DukkanMigrateFrom $DukkanMigrateFrom -1
        ${Else}
          ${ExitDo}
        ${EndIf}
      ${Loop}
      StrCpy $DukkanLastChar $DukkanMigrateFrom 1 -1
      ${If} $DukkanLastChar == "\"
        ; Root drive paths like "C:\" would escape the closing quote (\") in CommandLineToArgvW.
        StrCpy $DukkanMigrateFrom "$DukkanMigrateFrom\"
      ${EndIf}
      StrCpy $DukkanLaunchArgs '--consume-bridge-prefs --migrate-from "$DukkanMigrateFrom"'
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "$DukkanLaunchArgs"
    ${ElseIf} ${FileExists} "$APPDATA\com.dukkangames.port\bridge-prefs.json"
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "--consume-bridge-prefs"
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Remove only launcher shortcuts pointing to this launcher on full uninstall (never during /UPDATE).
  ; If the customer rolled back Grand Theft Auto VI.lnk to DukkanGamesPort.exe (or a custom target),
  ; leave their shortcut intact.
  ; NEVER delete user data, SavesVault, saves-backup-*, activation-receipt.json,
  ; bindings.ini, controls.ini, classic-backup, pre-v3-backup, DukkanGames Engine,
  ; DukkanGames Port, or Game Files.
  ${If} $UpdateMode <> 1
    !insertmacro IsShortcutTarget "$DESKTOP\DukkanGames Launcher.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $ShortcutTargetMatches
    ${If} $ShortcutTargetMatches = 1
      !insertmacro UnpinShortcut "$DESKTOP\DukkanGames Launcher.lnk"
      Delete "$DESKTOP\DukkanGames Launcher.lnk"
    ${EndIf}
    Delete "$DESKTOP\DukkanGamesLauncher.lnk"

    !insertmacro IsShortcutTarget "$DESKTOP\Grand Theft Auto VI.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $ShortcutTargetMatches
    ${If} $ShortcutTargetMatches = 1
      !insertmacro UnpinShortcut "$DESKTOP\Grand Theft Auto VI.lnk"
      Delete "$DESKTOP\Grand Theft Auto VI.lnk"
    ${EndIf}

    !insertmacro IsShortcutTarget "$SMPROGRAMS\Dukkan Games\Grand Theft Auto VI.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $ShortcutTargetMatches
    ${If} $ShortcutTargetMatches = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\Dukkan Games\Grand Theft Auto VI.lnk"
      Delete "$SMPROGRAMS\Dukkan Games\Grand Theft Auto VI.lnk"
    ${EndIf}

    !insertmacro IsShortcutTarget "$SMPROGRAMS\Grand Theft Auto VI.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $ShortcutTargetMatches
    ${If} $ShortcutTargetMatches = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\Grand Theft Auto VI.lnk"
      Delete "$SMPROGRAMS\Grand Theft Auto VI.lnk"
    ${EndIf}

    Delete "$SMPROGRAMS\Dukkan Games\DukkanGames Launcher.lnk"
    Delete "$SMPROGRAMS\Dukkan Games\DukkanGamesLauncher.lnk"
    RMDir "$SMPROGRAMS\Dukkan Games"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREFINISHPAGE
  ; Render a checked and disabled Desktop Shortcut checkbox on the Finish page
  ; using MUI2's ShowReadme slot (no forked installer.nsi template required).
  !ifdef MUI_FINISHPAGE_SHOWREADME
    !undef MUI_FINISHPAGE_SHOWREADME
  !endif
  !ifdef MUI_FINISHPAGE_SHOWREADME_TEXT
    !undef MUI_FINISHPAGE_SHOWREADME_TEXT
  !endif
  !ifdef MUI_FINISHPAGE_SHOWREADME_FUNCTION
    !undef MUI_FINISHPAGE_SHOWREADME_FUNCTION
  !endif
  !ifdef MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
    !undef MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
  !endif
  !ifdef MUI_FINISHPAGE_RUN_FUNCTION
    !undef MUI_FINISHPAGE_RUN_FUNCTION
  !endif
  !ifdef MUI_PAGE_CUSTOMFUNCTION_SHOW
    !undef MUI_PAGE_CUSTOMFUNCTION_SHOW
  !endif

  !define MUI_FINISHPAGE_RUN_FUNCTION DukkanRunWizard
  !define MUI_FINISHPAGE_SHOWREADME
  !define MUI_FINISHPAGE_SHOWREADME_TEXT "Create Desktop Shortcut (DukkanGames Launcher)"
  !define MUI_FINISHPAGE_SHOWREADME_FUNCTION DukkanNoOpShortcut
  !define MUI_PAGE_CUSTOMFUNCTION_SHOW DukkanFinishPageShow

  Function DukkanRunWizard
    nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
  FunctionEnd

  Function DukkanNoOpShortcut
    ; Shortcut is already unconditionally created in NSIS_HOOK_POSTINSTALL.
  FunctionEnd

  Function DukkanFinishPageShow
    ; Resolve Finish page controls dynamically because MUI_PAGE_FINISH declares
    ; $mui.FinishPage.* variables after NSIS_HOOK_PREFINISHPAGE expands.
    ; Non-reboot nsDialogs order in MUI2 Finish.nsh:
    ;   1200=Bitmap, 1201=Title, 1202=Text, 1203=Run checkbox, 1204=ShowReadme checkbox.
    ${IfNot} ${RebootFlag}
      Push $0
      Push $1
      Push $2
      FindWindow $0 "#32770" "" $HWNDPARENT
      ${If} $0 != 0
        GetDlgItem $1 $0 1203
        GetDlgItem $2 $0 1204
        ${If} $2 != 0
          ; Force the Desktop Shortcut checkbox checked and disabled (locked).
          SendMessage $2 ${BM_SETCHECK} ${BST_CHECKED} 0
          EnableWindow $2 0
          ; Localize labels at runtime (LCID 1025 = Arabic, fallback = English).
          ${If} $LANGUAGE == 1025
            SendMessage $2 ${WM_SETTEXT} 0 "STR:إنشاء اختصار سطح المكتب (DukkanGames Launcher)"
          ${Else}
            SendMessage $2 ${WM_SETTEXT} 0 "STR:Create Desktop Shortcut (DukkanGames Launcher)"
          ${EndIf}
        ${EndIf}
        ${If} $1 != 0
          ${If} $LANGUAGE == 1025
            SendMessage $1 ${WM_SETTEXT} 0 "STR:تشغيل DukkanGames Launcher"
          ${Else}
            SendMessage $1 ${WM_SETTEXT} 0 "STR:Run DukkanGames Launcher"
          ${EndIf}
        ${EndIf}
      ${EndIf}
      Pop $2
      Pop $1
      Pop $0
    ${EndIf}
  FunctionEnd
!macroend

!endif ; DUKKAN_HOOKS_INCLUDED