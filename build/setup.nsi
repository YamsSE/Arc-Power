; Arc Power - standard NSIS setup and uninstaller.
;
; This is the assisted (not one-click) per-machine installer. It restores the
; historical dark MUI look and page flow from build/installer.nsh (last live at
; commit 0776241): welcome -> directory -> overclocking-risk clause (mandatory
; accept) -> install -> rebuilt finish page with "Create .exe on Desktop" and
; "Launch now". The installer is intentionally standalone: it does not use
; electron-builder macros and does not depend on its generated installer body.
;
; Build it with scripts/build-nsis-setup.mjs, which generates the keep-list
; include from src-tauri/src/native_uninstall_policy.rs and passes the absolute
; payload, version and output paths:
;
;   node scripts/build-nsis-setup.mjs --payload <win-unpacked> --out <exe>
;
; The uninstaller supports /S (silent) and _?=<install dir> (in-place, no temp
; copy). User data is preserved unless the uninstall options checkbox is ticked.

Unicode true
RequestExecutionLevel admin
Name "Arc Power"
Caption "Arc Power Setup"
BrandingText "Arc Power"
SetCompressor /SOLID lzma
SetOverwrite on
AllowRootDirInstall false
CRCCheck on

!ifndef VERSION
  !error "VERSION is required, for example /DVERSION=1.4.0"
!endif
!ifndef PAYLOAD
  !error "PAYLOAD is required and must point at the staged win-unpacked folder"
!endif
!ifndef OUTFILE
  !define OUTFILE "Arc-Power_Installer.exe"
!endif

!define SETUP_ROOT "${__FILEDIR__}"
!define UNINSTALL_KEY "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

; Windows resource metadata. VERSION is a three-part numeric version; NSIS
; requires four numeric components here.
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=1033 "ProductName" "Arc Power"
VIAddVersionKey /LANG=1033 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "FileDescription" "Arc Power Setup"
VIAddVersionKey /LANG=1033 "CompanyName" "R.ID"
VIAddVersionKey /LANG=1033 "LegalCopyright" "R.ID"
VIAddVersionKey /LANG=1033 "OriginalFilename" "Arc-Power_Installer.exe"

OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\Arc Power"
Icon "${SETUP_ROOT}\installerIcon.ico"
UninstallIcon "${SETUP_ROOT}\installerIcon.ico"

; ---------------------------------------------------------------------------
; Historical Arc Power MUI palette and artwork. These defines must exist
; before MUI2.nsh is included.
; ---------------------------------------------------------------------------
!define MUI_BGCOLOR "090B12"
!define MUI_TEXTCOLOR "EAF6FF"
!define MUI_DIRECTORYPAGE_BGCOLOR "0D111B"
!define MUI_DIRECTORYPAGE_TEXTCOLOR "EAF6FF"
!define MUI_LICENSEPAGE_BGCOLOR "0D111B"
!define MUI_LICENSEPAGE_TEXTCOLOR "EAF6FF"
!define MUI_INSTFILESPAGE_COLORS "EAF6FF 0D111B"

!define MUI_ICON "${SETUP_ROOT}\installerIcon.ico"
!define MUI_UNICON "${SETUP_ROOT}\installerIcon.ico"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_BITMAP "${SETUP_ROOT}\installerHeader.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP "${SETUP_ROOT}\installerSidebar.bmp"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "${SETUP_ROOT}\installerSidebar.bmp"
!define MUI_ABORTWARNING

!define MUI_CUSTOMFUNCTION_GUIINIT "arcPowerInstallerGuiInit"
!define MUI_CUSTOMFUNCTION_UNGUIINIT "un.arcPowerInstallerGuiInit"

!define MUI_WELCOMEPAGE_TITLE "Welcome to Arc Power"
!define MUI_WELCOMEPAGE_TEXT "A focused control panel for Intel Arc graphics. Tune, monitor and manage your GPU from one clean workspace.$\r$\n$\r$\nSelect Next to continue with the installation."

!define MUI_DIRECTORYPAGE_TEXT_TOP "Arc Power will be installed in the following folder. Select Browse to choose another folder."

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"
!include "WinMessages.nsh"

!if /FileExists "${SETUP_ROOT}\generated\uninstall-keep.nsh"
  !include "${SETUP_ROOT}\generated\uninstall-keep.nsh"
!else
  !error "Missing generated keep-list include. Run: node scripts/build-nsis-setup.mjs --payload <win-unpacked>"
!endif

!if /FileExists "${PAYLOAD}\Arc Power.exe"
!else
  !error "Payload is missing Arc Power.exe: ${PAYLOAD}"
!endif
!if /FileExists "${PAYLOAD}\resources"
!else
  !error "Payload is missing resources\: ${PAYLOAD}"
!endif

; ---------------------------------------------------------------------------
; State shared by the pages and the install section.
; ---------------------------------------------------------------------------
Var ocAcknowledgedCheckbox
Var ocAcknowledged
Var desktopShortcutChecked
Var launchNowChecked
Var ocClauseDialog
Var finishDialog
Var unRemoveDataCheckbox
Var removeUserData
Var legacyRegistrationRemoved

; ---------------------------------------------------------------------------
; Theme helpers, recovered from build/installer.nsh.
; ---------------------------------------------------------------------------
!macro arcPowerThemeControlTreeBody TREE
  Exch $0
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  ${If} $0 != 0
    SetCtlColors $0 "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
    System::Call 'UXTHEME::SetWindowTheme(p$0,w"",w"")'
    System::Call 'user32::GetWindow(i r0, i 5) i .r1'
    ${While} $1 != 0
      Push $1
      Call "${TREE}"
      Pop $1
      System::Call 'user32::GetWindow(i r1, i 2) i .r2'
      StrCpy $1 $2
    ${EndWhile}
  ${EndIf}
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Exch $0
!macroend

!macro arcPowerThemeWizardChromeBody
  Push $0
  Push $1
  Push $2
  Push $3
  ; Theme the outer wizard first so exposed client-area pixels and the footer
  ; cannot fall back to the system white dialog brush.
  SetCtlColors $HWNDPARENT "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
  System::Call 'UXTHEME::SetWindowTheme(p$HWNDPARENT,w"",w"")'
  GetDlgItem $0 $HWNDPARENT 1028
  SetCtlColors $0 "" "${MUI_BGCOLOR}"
  GetDlgItem $0 $HWNDPARENT 1256
  SetCtlColors $0 "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
  GetDlgItem $0 $HWNDPARENT 1035
  SetCtlColors $0 "" "${MUI_BGCOLOR}"
  GetDlgItem $0 $HWNDPARENT 1045
  SetCtlColors $0 "" "${MUI_BGCOLOR}"
  StrCpy $1 1
  ${While} $1 <= 3
    GetDlgItem $0 $HWNDPARENT $1
    ${If} $0 != 0
      SetCtlColors $0 "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
      System::Call 'UXTHEME::SetWindowTheme(p$0,w"",w"")'
    ${EndIf}
    IntOp $1 $1 + 1
  ${EndWhile}
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro arcPowerInstallerGuiInitBody
  ; DWM COLORREF values are BGR: #0D111B, #1E9EEB and #EAF6FF.
  Push $0
  Push $1
  StrCpy $1 0x001B110D
  System::Call 'dwmapi::DwmSetWindowAttribute(i $HWNDPARENT, i 35, *i r1, i 4) i'
  StrCpy $1 0x00EB9E1E
  System::Call 'dwmapi::DwmSetWindowAttribute(i $HWNDPARENT, i 34, *i r1, i 4) i'
  StrCpy $1 0x00FFF6EA
  System::Call 'dwmapi::DwmSetWindowAttribute(i $HWNDPARENT, i 36, *i r1, i 4) i'
  Pop $1
  Pop $0
!macroend

Function arcPowerThemeControlTree
  !insertmacro arcPowerThemeControlTreeBody "arcPowerThemeControlTree"
FunctionEnd

Function un.arcPowerThemeControlTree
  !insertmacro arcPowerThemeControlTreeBody "un.arcPowerThemeControlTree"
FunctionEnd

Function arcPowerThemeWizardChrome
  !insertmacro arcPowerThemeWizardChromeBody
FunctionEnd

Function un.arcPowerThemeWizardChrome
  !insertmacro arcPowerThemeWizardChromeBody
FunctionEnd

Function arcPowerInstallerGuiInit
  !insertmacro arcPowerInstallerGuiInitBody
FunctionEnd

Function un.arcPowerInstallerGuiInit
  !insertmacro arcPowerInstallerGuiInitBody
FunctionEnd

Function arcPowerWelcomePageShow
  FindWindow $0 "#32770" "" $HWNDPARENT
  ${If} $0 != 0
    Push $0
    Call arcPowerThemeControlTree
    Pop $0
  ${EndIf}
FunctionEnd

Function arcPowerDirectoryPageShow
  FindWindow $0 "#32770" "" $HWNDPARENT
  ${If} $0 != 0
    Push $0
    Call arcPowerThemeControlTree
    Pop $0
  ${EndIf}
  Call arcPowerThemeWizardChrome
FunctionEnd

Function arcPowerInstallFilesPageShow
  FindWindow $0 "#32770" "" $HWNDPARENT
  ${If} $0 != 0
    Push $0
    Call arcPowerThemeControlTree
    Pop $0
  ${EndIf}
  Call arcPowerThemeWizardChrome
FunctionEnd

Function un.arcPowerWelcomePageShow
  FindWindow $0 "#32770" "" $HWNDPARENT
  ${If} $0 != 0
    Push $0
    Call un.arcPowerThemeControlTree
    Pop $0
  ${EndIf}
FunctionEnd

Function un.arcPowerInstallFilesPageShow
  FindWindow $0 "#32770" "" $HWNDPARENT
  ${If} $0 != 0
    Push $0
    Call un.arcPowerThemeControlTree
    Pop $0
  ${EndIf}
  Call un.arcPowerThemeWizardChrome
FunctionEnd

Function un.arcPowerFinishPageShow
  FindWindow $0 "#32770" "" $HWNDPARENT
  ${If} $0 != 0
    Push $0
    Call un.arcPowerThemeControlTree
    Pop $0
  ${EndIf}
  Call un.arcPowerThemeWizardChrome
FunctionEnd

; ---------------------------------------------------------------------------
; Silent-update desktop shortcut switch.
;
; Auto-update runs the setup with /S. The finish page is skipped, so its
; defaulted "Create .exe on Desktop" checkbox must not decide anything: honour
; it only in interactive mode and create the shortcut in silent mode only when
; the caller passes /DESKTOPSHORTCUT explicitly. That keeps a silent update
; from resurrecting a shortcut the user deleted after installing.
;
; $0 = 1 when /DESKTOPSHORTCUT is present as a whole argument, 0 otherwise.
; StrCmp is case-insensitive, matching Windows cmd/NSIS argument conventions;
; the boundary checks keep /DESKTOPSHORTCUT-anything from matching.
; ---------------------------------------------------------------------------
Function arcPowerDesktopShortcutRequested
  StrCpy $0 0
  ${GetParameters} $1
  StrLen $2 $1
  StrCpy $3 0
  arc_power_desktop_arg_loop:
    StrCpy $4 $1 16 $3
    StrCmp $4 "/DESKTOPSHORTCUT" 0 arc_power_desktop_arg_next
      ; Left boundary: start of the argument list or a separating space/tab.
      StrCmp $3 0 arc_power_desktop_arg_right
      IntOp $5 $3 - 1
      StrCpy $4 $1 1 $5
      StrCmp $4 " " arc_power_desktop_arg_right
      StrCmp $4 "$\t" arc_power_desktop_arg_right
      Goto arc_power_desktop_arg_next
    arc_power_desktop_arg_right:
      ; Right boundary: end of the argument list or a separating space/tab.
      IntOp $5 $3 + 16
      StrCpy $4 $1 1 $5
      StrCmp $4 "" arc_power_desktop_arg_found
      StrCmp $4 " " arc_power_desktop_arg_found
      StrCmp $4 "$\t" arc_power_desktop_arg_found
      Goto arc_power_desktop_arg_next
    arc_power_desktop_arg_found:
      StrCpy $0 1
      Return
    arc_power_desktop_arg_next:
      IntOp $3 $3 + 1
      IntCmp $3 $2 arc_power_desktop_arg_done arc_power_desktop_arg_loop arc_power_desktop_arg_done
  arc_power_desktop_arg_done:
FunctionEnd
; ---------------------------------------------------------------------------
; Compare registry install locations in every spelling Windows accepts: an
; extended-length ("\\?\") prefix and a trailing separator are optional, and
; StrCmp is case-insensitive like the registry's own path comparison.
; $0 in -> $0 out.
; ---------------------------------------------------------------------------
Function arcPowerNormalizeInstallLocation
  Exch $0
  Push $1
  Push $2
  StrCpy $1 $0
  StrLen $2 $1
  ${If} $2 > 0
    IntOp $2 $2 - 1
    StrCpy $0 $1 1 $2
    ${If} $0 == "\"
    ${OrIf} $0 == "/"
      StrCpy $1 $1 $2
    ${EndIf}
  ${EndIf}
  StrCpy $0 $1 4
  ${If} $0 == "\\?\"
    StrLen $2 $1
    IntOp $2 $2 - 4
    ${If} $2 > 0
      StrCpy $1 $1 $2 4
    ${Else}
      StrCpy $1 ""
    ${EndIf}
  ${EndIf}
  StrCpy $0 $1
  Pop $2
  Pop $1
  Exch $0
FunctionEnd

; ---------------------------------------------------------------------------
; Installer pages: welcome -> directory -> OC risk clause -> install -> finish.
; ---------------------------------------------------------------------------
!define MUI_PAGE_CUSTOMFUNCTION_SHOW "arcPowerWelcomePageShow"
!insertmacro MUI_PAGE_WELCOME

!define MUI_PAGE_CUSTOMFUNCTION_SHOW "arcPowerDirectoryPageShow"
!insertmacro MUI_PAGE_DIRECTORY

Page custom ocClausePageCreate ocClausePageLeave

!define MUI_PAGE_CUSTOMFUNCTION_SHOW "arcPowerInstallFilesPageShow"
!insertmacro MUI_PAGE_INSTFILES

; The historical finish page is rebuilt rather than the stock MUI finish page.
; Its "Launch now" checkbox is the custom-page equivalent of
; MUI_FINISHPAGE_RUN, and its "Create .exe on Desktop" checkbox gates the
; desktop shortcut.
Page custom finishPageCreate finishPageLeave

; ---------------------------------------------------------------------------
; OC risk clause page. Silent installs skip pages, so .onInit defaults
; $ocAcknowledged to 1; the interactive page starts the checkbox unchecked and
; the leave handler refuses to continue until it is ticked.
; ---------------------------------------------------------------------------
Function ocClausePageCreate
  !insertmacro MUI_HEADER_TEXT_PAGE "Overclocking risk notice" "Please read before continuing"
  nsDialogs::Create 1018
  Pop $ocClauseDialog
  ${If} $ocClauseDialog == error
    Abort
  ${EndIf}
  SetCtlColors $ocClauseDialog "" "${MUI_BGCOLOR}"
  ; The historical installer used a manual BS_AUTOCHECKBOX control because the
  ; bundled ${NSD_CreateCheckbox} macro produced a non-functioning checkbox on
  ; the user's machine. Keep the same control and place it above the text.
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 8u 100% 16u "I understand and accept the overclocking risk"
  Pop $ocAcknowledgedCheckbox
  SetCtlColors $ocAcknowledgedCheckbox "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
  ${NSD_SetState} $ocAcknowledgedCheckbox 0
  ${NSD_CreateLabel} 0 32u 100% 220u "Arc Power changes GPU power limits, temperatures, core/VRAM clocks, voltages and fan curves beyond the Intel-standard envelope. Overclocking or overvolting may:$\r$\n  - void your warranty;$\r$\n  - reduce the lifetime of your GPU, PSU or other components;$\r$\n  - cause instability, crashes, data loss or display corruption;$\r$\n  - overheat or damage hardware when used carelessly.$\r$\n$\r$\nYou use Arc Power at your own risk. The developer provides no warranty and accepts no liability for any damage resulting from its use.$\r$\n$\r$\nThis notice is shown once per install; the settings you apply with the tool are always your own responsibility."
  Pop $0
  SetCtlColors $0 "B4C2D8" "${MUI_BGCOLOR}"
  Push $ocClauseDialog
  Call arcPowerThemeControlTree
  Pop $0
  Call arcPowerThemeWizardChrome
  nsDialogs::Show
FunctionEnd

Function ocClausePageLeave
  ${NSD_GetState} $ocAcknowledgedCheckbox $ocAcknowledged
  ${If} $ocAcknowledged == 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "You must acknowledge the overclocking risk notice before you can install Arc Power."
    Abort
  ${EndIf}
FunctionEnd

; ---------------------------------------------------------------------------
; Rebuilt finish page: desktop shortcut and launch, both default checked.
; ---------------------------------------------------------------------------
Function finishPageCreate
  !insertmacro MUI_HEADER_TEXT_PAGE "Completing Arc Power Setup" "Arc Power was installed successfully"
  nsDialogs::Create 1018
  Pop $finishDialog
  ${If} $finishDialog == error
    Abort
  ${EndIf}
  SetCtlColors $finishDialog "" "${MUI_BGCOLOR}"
  ${NSD_CreateLabel} 0 0 100% 40u "Arc Power is installed. Choose the finishing actions below."
  Pop $0
  SetCtlColors $0 "B4C2D8" "${MUI_BGCOLOR}"
  ${If} $legacyRegistrationRemoved == 1
    ${NSD_CreateLabel} 0 24u 100% 30u "An older Arc Power uninstall registration was removed. Its files outside this installation folder were left in place and can be deleted manually."
    Pop $0
    SetCtlColors $0 "B4C2D8" "${MUI_BGCOLOR}"
  ${EndIf}
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 60u 100% 16u "Create .exe on Desktop"
  Pop $0
  SetCtlColors $0 "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
  ${NSD_SetState} $0 1
  StrCpy $desktopShortcutChecked 1
  ${NSD_OnClick} $0 finishPageDesktopCheckboxChanged
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 84u 100% 16u "Launch now"
  Pop $0
  SetCtlColors $0 "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
  ${NSD_SetState} $0 1
  StrCpy $launchNowChecked 1
  ${NSD_OnClick} $0 finishPageLaunchCheckboxChanged
  Push $finishDialog
  Call arcPowerThemeControlTree
  Pop $0
  Call arcPowerThemeWizardChrome
  ; The custom page is the last page; label the Next button "Finish".
  GetDlgItem $0 $HWNDPARENT 1
  SendMessage $0 0x000C 0 "STR:Finish"
  nsDialogs::Show
FunctionEnd

Function finishPageDesktopCheckboxChanged
  Pop $0
  ${NSD_GetState} $0 $desktopShortcutChecked
FunctionEnd

Function finishPageLaunchCheckboxChanged
  Pop $0
  ${NSD_GetState} $0 $launchNowChecked
FunctionEnd

Function finishPageLeave
  ; The install section creates the shortcut with the defaulted-var behavior
  ; (silent installs never see this page). If an interactive user unchecks the
  ; box, remove the shortcut so the checkbox is truthful in both modes.
  ${If} $desktopShortcutChecked == 0
    Delete "$DESKTOP\Arc Power.lnk"
    ClearErrors
  ${EndIf}
  ${If} $launchNowChecked == 1
    ExecShell "open" "$INSTDIR\Arc Power.exe"
  ${EndIf}
FunctionEnd

; ---------------------------------------------------------------------------
; Installer initialization.
; ---------------------------------------------------------------------------
Function .onInit
  SetRegView 64
  SetShellVarContext all
  ; Silent /S skips pages: default the page state to the normal interactive
  ; defaults. The OC checkbox is cleared again when its page is created.
  StrCpy $ocAcknowledged 1
  StrCpy $desktopShortcutChecked 1
  StrCpy $launchNowChecked 1
  StrCpy $legacyRegistrationRemoved 0
  ; Upgrade in place when the existing registration points at another folder,
  ; but never override an explicit /D= choice.
  ReadRegStr $0 HKLM "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} $INSTDIR == "$PROGRAMFILES64\Arc Power"
    StrCpy $INSTDIR $0
  ${EndIf}
  ; /D= can bypass AllowRootDirInstall; never install straight into a drive root.
  StrLen $0 $INSTDIR
  IntCmp $0 3 install_bad_path install_bad_path install_path_ok
  install_bad_path:
    MessageBox MB_ICONSTOP "Choose an installation folder other than a drive root."
    Abort
  install_path_ok:
FunctionEnd

; ---------------------------------------------------------------------------
; Installer section.
; ---------------------------------------------------------------------------
Section "Install"
  SetShellVarContext all
  SetRegView 64

  ; The cache is disposable; durable %APPDATA%\ArcPower profiles are not.
  ${If} $APPDATA != ""
    RMDir /r "$APPDATA\ArcPowerCache"
  ${EndIf}

  ClearErrors
  SetOutPath "$INSTDIR"
  File "${PAYLOAD}\Arc Power.exe"
  IfErrors 0 install_exe_ok
    MessageBox MB_ICONSTOP "Could not copy Arc Power.exe to $INSTDIR. Close Arc Power and try again."
    Abort
  install_exe_ok:
  ; The staged payload also carries the release notes; the native installer
  ; treats CHANGELOG.md as a known install-tree entry.
  !if /FileExists "${PAYLOAD}\CHANGELOG.md"
    File "${PAYLOAD}\CHANGELOG.md"
  !endif
  ClearErrors
  SetOutPath "$INSTDIR\resources"
  File /r "${PAYLOAD}\resources\*"
  IfErrors 0 install_files_ok
    MessageBox MB_ICONSTOP "Could not copy the Arc Power resources to $INSTDIR\resources. Close Arc Power and try again."
    Abort
  install_files_ok:

  ; Non-native-only payloads stage the Electron compatibility service beside
  ; the host. Native-only payloads do not contain this folder.
  !if /FileExists "${PAYLOAD}\compatibility-backend"
    ClearErrors
    SetOutPath "$INSTDIR\compatibility-backend"
    File /r "${PAYLOAD}\compatibility-backend\*"
    IfErrors 0 install_backend_ok
      MessageBox MB_ICONSTOP "Could not copy the Arc Power compatibility service to $INSTDIR\compatibility-backend. Close Arc Power and try again."
      Abort
    install_backend_ok:
  !endif

  ClearErrors
  WriteUninstaller "$INSTDIR\uninstall.exe"
  IfErrors install_uninstaller_failed
  Goto install_uninstaller_ok
  install_uninstaller_failed:
    MessageBox MB_ICONSTOP "Could not create the Arc Power uninstaller in $INSTDIR."
    Abort
  install_uninstaller_ok:

  ; Start Menu shortcut is always created for a per-machine install.
  CreateDirectory "$SMPROGRAMS"
  CreateShortCut "$SMPROGRAMS\Arc Power.lnk" "$INSTDIR\Arc Power.exe" "" "$INSTDIR\Arc Power.exe" 0 "" "" "Arc Power"

  ; Desktop shortcut:
  ;   - /DESKTOPSHORTCUT always creates it. That is the explicit opt-in a
  ;     silent auto-update must pass if it wants the shortcut;
  ;   - a silent install without the switch leaves it alone, so an update can
  ;     never resurrect a shortcut the user deleted after installing;
  ;   - an interactive install honours the finish-page checkbox, which is
  ;     ticked by default and unticking removes the shortcut again.
  Call arcPowerDesktopShortcutRequested
  StrCmp $0 1 install_desktop_shortcut_create
  IfSilent install_desktop_shortcut_done
  ${If} $desktopShortcutChecked == 1
    Goto install_desktop_shortcut_create
  ${EndIf}
  Goto install_desktop_shortcut_done
  install_desktop_shortcut_create:
    CreateShortCut "$DESKTOP\Arc Power.lnk" "$INSTDIR\Arc Power.exe" "" "$INSTDIR\Arc Power.exe" 0 "" "" "Arc Power"
  install_desktop_shortcut_done:

  ; An older Arc Power install leaves an HKCU uninstall registration behind: the
  ; 1.4.0 per-user install under ${LOCALAPPDATA}\Programs, and a moved or
  ; redirected install whose InstallLocation is this same folder spelled with an
  ; extended-length ("\\?\") prefix or a trailing separator. Only the
  ; registration is ours to remove, never the folder or its files. A missing
  ; value, a custom folder, another user's profile or any other location is left
  ; alone. Under elevation HKCU and ${LOCALAPPDATA} resolve to the elevating user,
  ; so a standard user who authenticated as a different administrator is
  ; untouched; that conservative miss is preferable to deleting a stranger's key.
  StrCpy $legacyRegistrationRemoved 0
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 == ""
    Goto install_legacy_registration_done
  ${EndIf}
  ; $1 = recorded location, $2 = this install folder, $3 = the 1.4.0 per-user
  ; folder. All three are normalized so every spelling of one folder compares
  ; equal (StrCmp is case-insensitive, like the registry path comparison).
  Push $0
  Call arcPowerNormalizeInstallLocation
  Pop $1
  Push "$INSTDIR"
  Call arcPowerNormalizeInstallLocation
  Pop $2
  Push "$LOCALAPPDATA\Programs\Arc Power"
  Call arcPowerNormalizeInstallLocation
  Pop $3
  StrCmp $1 $2 install_legacy_registration_remove
  StrCmp $1 $3 install_legacy_registration_remove
  Goto install_legacy_registration_done
  install_legacy_registration_remove:
    ClearErrors
    DeleteRegKey HKCU "${UNINSTALL_KEY}"
    IfErrors install_legacy_registration_done
    StrCpy $legacyRegistrationRemoved 1
    DetailPrint "Removed a stale Arc Power uninstall registration for $1; its files were left in place."
  install_legacy_registration_done:

  ; EstimatedSize is in KB and must be written as a DWORD.
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0

  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "Arc Power"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "R.ID"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" '"$INSTDIR\Arc Power.exe"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "EstimatedSize" "$0"
SectionEnd

; ---------------------------------------------------------------------------
; Uninstaller pages.
; ---------------------------------------------------------------------------
!define MUI_PAGE_CUSTOMFUNCTION_SHOW "un.arcPowerWelcomePageShow"
!insertmacro MUI_UNPAGE_WELCOME

UninstPage custom un.uninstallOptionsPageCreate un.uninstallOptionsPageLeave

!define MUI_PAGE_CUSTOMFUNCTION_SHOW "un.arcPowerInstallFilesPageShow"
!insertmacro MUI_UNPAGE_INSTFILES

!define MUI_PAGE_CUSTOMFUNCTION_SHOW "un.arcPowerFinishPageShow"
!insertmacro MUI_UNPAGE_FINISH

!insertmacro MUI_LANGUAGE "English"

; ---------------------------------------------------------------------------
; Uninstall options page: settings/profiles are kept unless this is ticked.
; ---------------------------------------------------------------------------
Function un.uninstallOptionsPageCreate
  !insertmacro MUI_HEADER_TEXT_PAGE "Uninstall Arc Power" "Choose what to remove"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  SetCtlColors $0 "" "${MUI_BGCOLOR}"
  ${NSD_CreateLabel} 0 0 100% 48u "Arc Power will be removed from this computer. Your settings and profiles are kept unless you choose to remove them below. Recordings stored outside the Arc Power settings folder are never deleted."
  Pop $1
  SetCtlColors $1 "B4C2D8" "${MUI_BGCOLOR}"
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 56u 100% 18u "Also remove my settings and profiles"
  Pop $unRemoveDataCheckbox
  SetCtlColors $unRemoveDataCheckbox "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
  ${NSD_SetState} $unRemoveDataCheckbox 0
  ${NSD_CreateLabel} 0 84u 100% 100u "Kept even when checked: recording.json (recording index and output location), runtime-version.json (update handshake) and TuningQuarantine (GPU boot-session safety gate). Only the Arc Power settings folder is considered; a recordings folder configured inside it makes the uninstaller keep the settings and profiles instead."
  Pop $1
  SetCtlColors $1 "B4C2D8" "${MUI_BGCOLOR}"
  Push $0
  Call un.arcPowerThemeControlTree
  Pop $0
  Call un.arcPowerThemeWizardChrome
  GetDlgItem $0 $HWNDPARENT 1
  SendMessage $0 0x000C 0 "STR:Uninstall"
  nsDialogs::Show
FunctionEnd

Function un.uninstallOptionsPageLeave
  ${NSD_GetState} $unRemoveDataCheckbox $removeUserData
FunctionEnd

; ---------------------------------------------------------------------------
; Uninstaller initialization and safety guards.
; ---------------------------------------------------------------------------
Function un.onInit
  SetRegView 64
  SetShellVarContext all
  StrCpy $removeUserData 0

  UserInfo::GetAccountType
  Pop $0
  StrCmp $0 "Admin" un_oninit_admin_ok
    MessageBox MB_OK|MB_ICONSTOP "Arc Power must be uninstalled by an administrator."
    Abort
  un_oninit_admin_ok:

  ; _?=<install dir> selects NSIS in-place mode (no temp copy). NSIS already
  ; set $INSTDIR from it. Parse the raw command line instead of GetOptions,
  ; which stops at the first space and would truncate the default
  ; "Program Files" path. A mismatched target is rejected before the section
  ; is allowed to delete anything.
  ${GetParameters} $0
  StrCpy $1 0
  un_oninit_find_inplace:
    StrCpy $2 $0 3 $1
    StrCmp $2 "_?=" un_oninit_have_inplace
    StrCmp $2 "" un_oninit_no_inplace
    IntOp $1 $1 + 1
    Goto un_oninit_find_inplace
  un_oninit_have_inplace:
    IntOp $1 $1 + 3
    StrCpy $2 $0 "" $1
    StrCpy $3 $2 1
    StrCmp $3 '"' 0 un_oninit_inplace_unquoted
      StrCpy $2 $2 -1 1
    un_oninit_inplace_unquoted:
    GetFullPathName $3 $2
    GetFullPathName $4 $INSTDIR
    StrCmp $3 $4 un_oninit_inplace_ok
      MessageBox MB_OK|MB_ICONSTOP "The _?= uninstall folder does not match the Arc Power installation folder."
      Abort
    un_oninit_inplace_ok:
  un_oninit_no_inplace:

  ; Refuse root or tiny paths, and require an Arc Power image. This keeps a
  ; malformed _?= or a damaged registry value from turning RMDir into a wipe.
  StrLen $0 $INSTDIR
  IntCmp $0 3 un_oninit_bad_path un_oninit_bad_path un_oninit_check_image
  un_oninit_check_image:
  IfFileExists "$INSTDIR\uninstall.exe" un_oninit_done
  IfFileExists "$INSTDIR\Arc Power.exe" un_oninit_done
  un_oninit_bad_path:
    MessageBox MB_OK|MB_ICONSTOP "Arc Power does not appear to be installed in $INSTDIR. Nothing was removed."
    Abort
  un_oninit_done:
FunctionEnd

; ---------------------------------------------------------------------------
; Uninstaller helpers.
; ---------------------------------------------------------------------------
!macro ARC_POWER_KILL_IMAGE IMAGE
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /T /IM "${IMAGE}"'
  Pop $0
!macroend

Function un.StopArcPowerProcesses
  Push $0
  !insertmacro ARC_POWER_KILL_IMAGE "Arc Power.exe"
  !insertmacro ARC_POWER_KILL_IMAGE "ascent-obs.exe"
  !insertmacro ARC_POWER_KILL_IMAGE "ArcPower.Backend.exe"
  !insertmacro ARC_POWER_KILL_IMAGE "ArcPower.LhmBridge.exe"
  !insertmacro ARC_POWER_KILL_IMAGE "ArcPower.ScreenSharpen.exe"
  Pop $0
FunctionEnd

; Case-insensitive substring test used by the recordings guard below.
; StrCmp compares case-insensitively, matching the profile's filesystem.
; $R0 = text, $R1 = needle, $R2 = 1 when found. Only $0-$3 are used.
Function un.arcPowerTextContainsIgnoreCase
  Push $0
  Push $1
  Push $2
  Push $3
  StrCpy $R2 0
  StrLen $0 $R1
  StrCmp $0 0 un_text_contains_done
  StrLen $1 $R0
  StrCpy $3 0
  un_text_contains_loop:
    IntOp $2 $3 + $0
    IntCmp $2 $1 un_text_contains_slice un_text_contains_slice un_text_contains_absent
  un_text_contains_slice:
    StrCpy $2 $R0 $0 $3
    StrCmp $2 $R1 un_text_contains_found
    IntOp $3 $3 + 1
    Goto un_text_contains_loop
  un_text_contains_found:
    StrCpy $R2 1
    Goto un_text_contains_done
  un_text_contains_absent:
    StrCpy $R2 0
  un_text_contains_done:
    Pop $3
    Pop $2
    Pop $1
    Pop $0
FunctionEnd

; Refuse the opt-in "remove my settings and profiles" cleanup when the
; configured recordings folder lives inside %APPDATA%\ArcPower, mirroring the
; Rust policy in native_uninstall_policy.rs. Full JSON parsing is impractical
; in NSIS, so this is a raw-text substring test and it is deliberately
; one-sided: unreadable, oversized or otherwise unverifiable input keeps the
; settings too. It can therefore only over-keep, never over-delete.
;
; recording.json escapes backslashes ("C:\\...\\ArcPower"), so both the plain
; and escaped spellings of the profile path are searched, case-insensitively.
; An in-profile recording location that uses forward slashes or an 8.3 alias
; is outside what this cheap check can see; the Rust policy remains the
; authoritative decision and this guard only adds a refusal.
;
; $R0 = 1 means "skip profile cleanup"; the caller tells the user why.
Function un.ProfileRecordingsInsideProfile
  StrCpy $R0 0
  ${If} $APPDATA == ""
    Return
  ${EndIf}
  StrCpy $R9 "$APPDATA\ArcPower\recording.json"
  ${IfNot} ${FileExists} "$R9"
    Return
  ${EndIf}

  ; Needle 1: the plain profile path, with single backslashes.
  StrCpy $R1 "$APPDATA\ArcPower"
  ; Needle 2: the same path with every backslash doubled, as JSON stores it.
  StrCpy $R3 ""
  StrCpy $0 0
  un_profile_recording_escape:
    StrCpy $1 $R1 1 $0
    StrCmp $1 "" un_profile_recording_escape_done
    StrCmp $1 "\" 0 un_profile_recording_escape_copy
      StrCpy $R3 "$R3\\"
      Goto un_profile_recording_escape_next
    un_profile_recording_escape_copy:
      StrCpy $R3 "$R3$1"
    un_profile_recording_escape_next:
      IntOp $0 $0 + 1
      Goto un_profile_recording_escape
  un_profile_recording_escape_done:

  ClearErrors
  FileOpen $R8 "$R9" r
  ${If} $R8 == ""
    StrCpy $R0 1
    Return
  ${EndIf}
  StrCpy $R7 0        ; chunks read (bounded)
  StrCpy $R6 ""       ; tail carried from the previous chunk
  un_profile_recording_read:
    StrCpy $R5 ""
    FileRead $R8 $R5 1024
    StrCmp $R5 "" un_profile_recording_eof
    StrCpy $R4 "$R6$R5"
    StrCpy $0 $R4
    StrCpy $1 "$APPDATA\ArcPower"
    Call un.arcPowerTextContainsIgnoreCase
    ${If} $R2 == 1
      Goto un_profile_recording_keep
    ${EndIf}
    StrCpy $0 $R4
    StrCpy $1 $R3
    Call un.arcPowerTextContainsIgnoreCase
    ${If} $R2 == 1
      Goto un_profile_recording_keep
    ${EndIf}
    ; Carry the tail so a path split across two reads is still matched.
    StrLen $R5 $R4
    IntCmp $R5 256 un_profile_recording_carry_short un_profile_recording_carry_short un_profile_recording_carry_take
  un_profile_recording_carry_short:
    StrCpy $R6 $R4
    Goto un_profile_recording_carry_done
  un_profile_recording_carry_take:
    IntOp $R5 $R5 - 256
    StrCpy $R6 $R4 256 $R5
  un_profile_recording_carry_done:
    IntOp $R7 $R7 + 1
    IntCmp $R7 512 un_profile_recording_too_large un_profile_recording_read un_profile_recording_too_large
  un_profile_recording_eof:
    Goto un_profile_recording_done
  un_profile_recording_keep:
    StrCpy $R0 1
    Goto un_profile_recording_done
  un_profile_recording_too_large:
    ; The configured location was not found in the scanned prefix. Keeping the
    ; settings is the only safe answer when the file is too large to check.
    StrCpy $R0 1
  un_profile_recording_done:
    FileClose $R8
FunctionEnd
; Delete direct children of %APPDATA%\ArcPower except the generated keep-list
; (recording.json, runtime-version.json, TuningQuarantine). The profile root
; itself is never removed. Before deleting anything, refuse the whole cleanup
; when recording.json configures a recordings folder inside the profile: the
; opt-in checkbox must never delete the user's recordings, and keeping the
; settings is always preferable to that. The Rust policy is authoritative; the
; NSIS guard is a conservative mirror that can only over-keep.
Function un.RemoveProfileChildren
  ${If} $APPDATA == ""
    Return
  ${EndIf}
  Call un.ProfileRecordingsInsideProfile
  ${If} $R0 == 1
    IfSilent un_profile_cleanup_kept
    MessageBox MB_OK|MB_ICONINFORMATION "Arc Power kept your settings and profiles because your recordings folder is configured inside the Arc Power settings folder. Move the recordings folder somewhere else, then run the uninstaller again to remove settings and profiles."
    un_profile_cleanup_kept:
    Return
  ${EndIf}
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  FindFirst $0 $1 "$APPDATA\ArcPower\*.*"
  IfErrors un_profile_done
  un_profile_loop:
    StrCmp $1 "" un_profile_done
    StrCmp $1 "." un_profile_next
    StrCmp $1 ".." un_profile_next
    !insertmacro ARC_POWER_PROFILE_CHILD_KEPT "$1" $2
    ${If} $2 == 1
      Goto un_profile_next
    ${EndIf}
    ; Never follow a junction or symlink while deleting profile children.
    System::Call 'kernel32::GetFileAttributesW(w "$APPDATA\ArcPower\$1") i .r3'
    IntOp $3 $3 & 0x400
    ${If} $3 != 0
      Goto un_profile_next
    ${EndIf}
    ; Remove an empty directory first; otherwise distinguish a directory from
    ; a file by whether it can be enumerated.
    ClearErrors
    RMDir "$APPDATA\ArcPower\$1"
    IfErrors 0 un_profile_next
    FindFirst $3 $4 "$APPDATA\ArcPower\$1\*"
    IfErrors un_profile_delete_file
      FindClose $3
      RMDir /r "$APPDATA\ArcPower\$1"
      Goto un_profile_next
    un_profile_delete_file:
      Delete "$APPDATA\ArcPower\$1"
    un_profile_next:
    FindNext $0 $1
    Goto un_profile_loop
  un_profile_done:
  FindClose $0
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

; ---------------------------------------------------------------------------
; Uninstall section. Process termination and startup-registration cleanup come
; before any file or profile deletion; the uninstall registry key is removed
; last so a failed run can still be repeated from Apps & features.
; ---------------------------------------------------------------------------
Section "Uninstall"
  SetShellVarContext all
  SetRegView 64

  Call un.StopArcPowerProcesses
  Sleep 700

  ; Logon tasks created by the app (current and legacy names).
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "ArcPowerStartup" /F'
  Pop $0
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "ArcPowerBootApply" /F'
  Pop $0
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "ArcPowerAppOnBoot" /F'
  Pop $0
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "ArcPowerApplyOnBoot" /F'
  Pop $0

  ; HKCU Run values created by the app (current and legacy names).
  DeleteRegValue HKCU "${RUN_KEY}" "ArcPower"
  DeleteRegValue HKCU "${RUN_KEY}" "ArcPowerRTSS"
  DeleteRegValue HKCU "${RUN_KEY}" "Arc Power"

  ; Both shortcuts created by this installer. These are raw best-effort
  ; deletions: a missing file or one released a moment late must not fail a
  ; silent uninstall, which has no page on which to report it.
  ClearErrors
  Delete "$SMPROGRAMS\Arc Power.lnk"
  Delete "$DESKTOP\Arc Power.lnk"
  ClearErrors

  ; User data is preserved by default. The opt-in checkbox removes profile
  ; children except the generated keep-list.
  ${If} $removeUserData == 1
    Call un.RemoveProfileChildren
  ${EndIf}

  ; The cache is disposable and is separate from the durable profile.
  ${If} $APPDATA != ""
    RMDir /r "$APPDATA\ArcPowerCache"
  ${EndIf}

  ; Remove the install tree. If anything other than the in-place uninstaller
  ; remains locked, schedule it for reboot instead of silently leaving it.
  ; Best effort: whatever stays locked is detected below and retried at reboot.
  ClearErrors
  RMDir /r "$INSTDIR"
  ClearErrors

  StrCpy $2 0
  FindFirst $0 $1 "$INSTDIR\*.*"
  IfErrors un_no_leftovers
  un_leftover_loop:
    StrCmp $1 "" un_leftover_done
    StrCmp $1 "." un_leftover_next
    StrCmp $1 ".." un_leftover_next
    StrCmp $1 "uninstall.exe" un_leftover_next
    StrCpy $2 1
    Goto un_leftover_done
  un_leftover_next:
    FindNext $0 $1
    Goto un_leftover_loop
  un_leftover_done:
  FindClose $0
  ${If} $2 == 1
    RMDir /r /REBOOTOK "$INSTDIR"
    SetRebootFlag true
    Goto un_delete_registration
  ${EndIf}
  un_no_leftovers:

  ; Self-delete. A normal uninstall runs from a temp copy that NSIS removes on
  ; exit. With _?=$INSTDIR the running image cannot delete itself, so a
  ; detached helper waits for this process and then removes it and the folder.
  StrCmp $EXEPATH "$INSTDIR\uninstall.exe" un_self_delete un_delete_registration
  un_self_delete:
  System::Call 'kernel32::GetCurrentProcessId() i .r0'
  FileOpen $1 "$TEMP\ArcPower-uninstall-cleanup.cmd" w
  IfErrors un_self_delete_reboot
  FileWrite $1 "@echo off$\r$\n"
  FileWrite $1 ":wait$\r$\n"
  FileWrite $1 "$\"$SYSDIR\tasklist.exe$\" /FI $\"PID eq $0$\" 2>nul | $\"$SYSDIR\find.exe$\" $\"$0$\" >nul$\r$\n"
  FileWrite $1 "if not errorlevel 1 ( $\"$SYSDIR\ping.exe$\" 127.0.0.1 -n 2 >nul & goto wait )$\r$\n"
  ; A silent uninstall has no UI for a retry, so the detached helper retries
  ; a bounded number of times while antivirus or a still-exiting process
  ; releases the image and folder.
  FileWrite $1 "set tries=0$\r$\n"
  FileWrite $1 ":retry$\r$\n"
  FileWrite $1 "del /f /q $\"$INSTDIR\uninstall.exe$\" >nul 2>&1$\r$\n"
  FileWrite $1 "rmdir $\"$INSTDIR$\" >nul 2>&1$\r$\n"
  FileWrite $1 "set /a tries+=1$\r$\n"
  FileWrite $1 "if %tries% GEQ 10 goto giveup$\r$\n"
  FileWrite $1 "if exist $\"$INSTDIR$\" ( $\"$SYSDIR\ping.exe$\" 127.0.0.1 -n 2 >nul & goto retry )$\r$\n"
  FileWrite $1 ":giveup$\r$\n"
  FileWrite $1 "del /f /q $\"%~f0$\" >nul 2>&1$\r$\n"
  FileClose $1
  ExecShell "open" "$TEMP\ArcPower-uninstall-cleanup.cmd" "" SW_HIDE
  IfErrors un_self_delete_reboot
  Goto un_delete_registration
  un_self_delete_reboot:
    Delete /REBOOTOK "$INSTDIR\uninstall.exe"
    RMDir /REBOOTOK "$INSTDIR"
    SetRebootFlag true

  un_delete_registration:
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
SectionEnd