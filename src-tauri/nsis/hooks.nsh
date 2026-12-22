; DukkanGames Launcher v3 — Tauri v2 NSIS Installer Hooks
; Included by Tauri's bundler via bundle.windows.nsis.installerHooks.
; UTF-8 with BOM is required by Unicode NSIS for Arabic UI strings.

!ifndef DUKKAN_HOOKS_INCLUDED
!define DUKKAN_HOOKS_INCLUDED

!define /ifndef MAX_PATH 260
!define /ifndef SLGP_RAWPATH 4
!define /ifndef SYNCHRONIZE 0x00100000

Var DukkanWaitPid
Var DukkanMigrateFrom
Var DukkanLaunchArgs
Var DukkanLnkTarget
Var DukkanLnkIcon

!macro DukkanRewriteStaleGtaShortcut lnkPath
  !define _DukLnkId ${__LINE__}
  ${If} ${FileExists} "${lnkPath}"
    StrCpy $DukkanLnkTarget ""
    !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
    ${If} $0 P<> 0
      ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
      ${If} $1 P<> 0
        ${IPersistFile::Load} $1 '("${lnkPath}",0).r3'
        ${If} $3 = 0
          ${IShellLink::GetPath} $0 '(.r2,${MAX_PATH},0,${SLGP_RAWPATH}).r4'
          ${If} $4 = 0
            StrCpy $DukkanLnkTarget $2
          ${EndIf}
        ${EndIf}
        ${IUnknown::Release} $1 ""
      ${EndIf}
      ${IUnknown::Release} $0 ""
    ${EndIf}
    ${If} $DukkanLnkTarget != ""
      ${StrLoc} $3 $DukkanLnkTarget "DukkanGamesPort.exe" ">"
      ${If} $3 != ""
        StrCpy $DukkanLnkIcon "$INSTDIR\${MAINBINARYNAME}.exe"
        ${If} ${FileExists} "$INSTDIR\game-icon.ico"
          StrCpy $DukkanLnkIcon "$INSTDIR\game-icon.ico"
        ${EndIf}
        SetOutPath "$INSTDIR"
        CreateShortCut "${lnkPath}" "$INSTDIR\${MAINBINARYNAME}.exe" "--quick-play" "$DukkanLnkIcon" 0
      ${EndIf}
    ${EndIf}
  ${EndIf}
  !undef _DukLnkId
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

  ; Repair stale Grand Theft Auto VI shortcuts that still point at DukkanGamesPort.exe.
  !insertmacro DukkanRewriteStaleGtaShortcut "$DESKTOP\Grand Theft Auto VI.lnk"
  !insertmacro DukkanRewriteStaleGtaShortcut "$SMPROGRAMS\Grand Theft Auto VI.lnk"
  !insertmacro DukkanRewriteStaleGtaShortcut "$SMPROGRAMS\Dukkan Games\Grand Theft Auto VI.lnk"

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
  ; Remove only launcher shortcuts. NEVER delete user data, SavesVault,
  ; saves-backup-*, activation-receipt.json, bindings.ini, controls.ini, or Game Files.
  Delete "$DESKTOP\DukkanGames Launcher.lnk"
  Delete "$DESKTOP\DukkanGamesLauncher.lnk"
  Delete "$DESKTOP\Grand Theft Auto VI.lnk"
  Delete "$SMPROGRAMS\Dukkan Games\*.lnk"
  RMDir "$SMPROGRAMS\Dukkan Games"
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
    ; Force the Desktop Shortcut checkbox checked and disabled (locked).
    SendMessage $mui.FinishPage.ShowReadme ${BM_SETCHECK} ${BST_CHECKED} 0
    EnableWindow $mui.FinishPage.ShowReadme 0

    ; Localize labels at runtime (LCID 1025 = Arabic, fallback = English).
    ${If} $LANGUAGE == 1025
      SendMessage $mui.FinishPage.ShowReadme ${WM_SETTEXT} 0 "STR:إنشاء اختصار سطح المكتب (DukkanGames Launcher)"
      SendMessage $mui.FinishPage.Run ${WM_SETTEXT} 0 "STR:تشغيل DukkanGames Launcher"
    ${Else}
      SendMessage $mui.FinishPage.ShowReadme ${WM_SETTEXT} 0 "STR:Create Desktop Shortcut (DukkanGames Launcher)"
      SendMessage $mui.FinishPage.Run ${WM_SETTEXT} 0 "STR:Run DukkanGames Launcher"
    ${EndIf}
  FunctionEnd
!macroend

!endif ; DUKKAN_HOOKS_INCLUDED