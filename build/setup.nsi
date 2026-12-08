; Arc Power - standard NSIS setup and uninstaller.
;
; This is the assisted (not one-click) per-machine installer. It keeps the
; historical page flow from build/installer.nsh (last live at commit 0776241):
; welcome -> directory -> overclocking-risk clause (mandatory accept) -> install
; -> rebuilt finish page with "Create a desktop shortcut" and "Launch now", but
; presents it with native Windows visual styles instead of the old dark palette.
; The installer is intentionally standalone: it does not use electron-builder
; macros and does not depend on its generated installer body.
;
; Build it with scripts/build-nsis-setup.mjs, which generates the keep-list
; include from src-tauri/src/native_uninstall_policy.rs and passes the absolute
; payload, version and output paths:
;
;   node scripts/build-nsis-setup.mjs --payload <win-unpacked> --out <exe>
;
; The uninstaller supports /S (silent) and _?=<install dir> (in-place, no temp
; copy). User data is preserved unless the uninstall options checkbox is ticked,
; and the delete/keep decision for that opt-in is not made here: the uninstaller
; asks the installed app (--plan-profile-cleanup) so the policy in
; src-tauri/src/native_uninstall_policy.rs has exactly one implementation.

Unicode true
RequestExecutionLevel admin
; Let Windows scale the wizard on high-DPI displays instead of bitmap-stretching
; it. NSIS has no per-monitor awareness switch; system awareness is the maximum
; this compiler offers.
ManifestDPIAware true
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
VIAddVersionKey /LANG=1033 "CompanyName" "Arc Power ~ Yams"
VIAddVersionKey /LANG=1033 "LegalCopyright" "Arc Power ~ Yams"
VIAddVersionKey /LANG=1033 "OriginalFilename" "Arc-Power_Installer.exe"

OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\Arc Power"
Icon "${SETUP_ROOT}\installerIcon.ico"
UninstallIcon "${SETUP_ROOT}\installerIcon.ico"

; ---------------------------------------------------------------------------
; Native (light) presentation; defines precede MUI2.nsh. Do not add
; MUI_DIRECTORYPAGE_BGCOLOR, MUI_LICENSEPAGE_* or MUI_INSTFILESPAGE_COLORS
; (unset, pages stay native). The bar is themed because MUI2 sets XPStyle
; On (Interface.nsh:105): the comctl32 v6 manifest dependency it adds is
; in the built exe. MUI_INSTFILESPAGE_COLORS "/windows" is not the bar -
; it only feeds InstallColors (details-log / install-info colours), and
; InstProgressFlags smooth only picks animation. No colour lever under
; visual styles: colored / PBM_SETBARCOLOR are no-ops there; clearing
; the theme gives the classic segmented bar - a regression, leave it alone.
; ---------------------------------------------------------------------------
!define MUI_BGCOLOR "FFFFFF"
!define MUI_TEXTCOLOR "000000"

!define MUI_ICON "${SETUP_ROOT}\installerIcon.ico"
!define MUI_UNICON "${SETUP_ROOT}\installerIcon.ico"

; ---------------------------------------------------------------------------
; Branding art: never let MUI stretch a bitmap.
;
; MUI2's default MUI_HEADERIMAGE_BITMAP_STRETCH is FitControl, which emits
; SetBrandingImage /RESIZETOFIT. The runtime then does GetClientRect and
; LoadImage(..., fitw*right, fith*bottom) (exec.c), stretching the bitmap into
; the control with no filtering, x and y independently. The header control is
; 100x35 dialog units and the welcome-page bitmap 109x193, and their pixel size
; follows the dialog font's DLU base (Segoe UI 9 here, from SetFont below) at
; the system DPI, so a single authored bitmap is resampled at most scalings.
;
; NoStretchNoCropNoAlign is the only valid "do not resize" value: NoStretch and
; Stretch are not valid in NSIS 3.0.4.1, which warns and falls back to FitControl.
; These images are MUI's compile-time copies, loaded at their natural size;
; .onGUIInit then swaps in the variant that matches the control (arcPowerDpiArt).
; ---------------------------------------------------------------------------
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_BITMAP "${SETUP_ROOT}\installerHeader.bmp"
!define MUI_HEADERIMAGE_BITMAP_STRETCH "NoStretchNoCropNoAlign"
!define MUI_WELCOMEFINISHPAGE_BITMAP "${SETUP_ROOT}\installerSidebar.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP_STRETCH "NoStretchNoCropNoAlign"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "${SETUP_ROOT}\installerSidebar.bmp"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP_STRETCH "NoStretchNoCropNoAlign"
!define MUI_CUSTOMFUNCTION_GUIINIT "arcPowerDpiArt"
!define MUI_CUSTOMFUNCTION_UNGUIINIT "un.arcPowerDpiArt"

!define MUI_ABORTWARNING

!define MUI_WELCOMEPAGE_TITLE "Welcome to Arc Power"
!define MUI_WELCOMEPAGE_TEXT "A focused control panel for Intel Arc graphics. Tune, monitor and manage your GPU from one clean workspace.$\r$\n$\r$\nSelect Next to continue with the installation."

!define MUI_DIRECTORYPAGE_TEXT_TOP "Arc Power will be installed in the following folder. Select Browse to choose another folder."

; MUI2 has no font define; SetFont is the supported lever. It must run before
; the MUI defines are expanded. Segoe UI is the Windows 7+ system UI font.
SetFont "Segoe UI" 9

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"
!include "WinMessages.nsh"
!include "WinCore.nsh"

!if /FileExists "${SETUP_ROOT}\generated\uninstall-keep.nsh"
  !include "${SETUP_ROOT}\generated\uninstall-keep.nsh"
!else
  !error "Missing generated keep-list include. Run: node scripts/build-nsis-setup.mjs --payload <win-unpacked>"
!endif

!if /FileExists "${SETUP_ROOT}\generated\installer-art.nsh"
  !include "${SETUP_ROOT}\generated\installer-art.nsh"
!else
  !error "Missing generated branding-art include. Run: node scripts/build-installer-art.mjs"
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

; DPI-matched branding art; filled by the ARC_POWER_ART_BODY hook in .onGUIInit.
Var arcPowerDpi
Var arcPowerArtLevel

; No theming helpers live here. Native visual styles are left enabled, so the
; OS draws footer buttons, the directory Browse button, checkboxes and the
; install progress bar. Clearing a control's theme would switch it back to the
; classic (unthemed) look, and per-control colour overrides would be ignored
; under the theme anyway, so neither has a place in a light/native wizard.

; ---------------------------------------------------------------------------
; Silent-update desktop shortcut switch.
;
; Auto-update runs the setup with /S. The finish page is skipped, so its
; defaulted "Create a desktop shortcut" checkbox must not decide anything: honour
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
!insertmacro MUI_PAGE_WELCOME

!insertmacro MUI_PAGE_DIRECTORY

Page custom ocClausePageCreate ocClausePageLeave

!insertmacro MUI_PAGE_INSTFILES

; The historical finish page is rebuilt rather than the stock MUI finish page.
; Its "Launch now" checkbox is the custom-page equivalent of
; MUI_FINISHPAGE_RUN, and its "Create a desktop shortcut" checkbox gates the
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
  ; The historical installer used a manual BS_AUTOCHECKBOX control because the
  ; bundled ${NSD_CreateCheckbox} macro produced a non-functioning checkbox on
  ; the user's machine. Keep the same control and place it above the text.
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 8u 100% 16u "I understand and accept the overclocking risk"
  Pop $ocAcknowledgedCheckbox
  ${NSD_SetState} $ocAcknowledgedCheckbox 0
  ${NSD_CreateLabel} 0 32u 100% 220u "Arc Power changes GPU power limits, temperatures, core/VRAM clocks, voltages and fan curves beyond the Intel-standard envelope. Overclocking or overvolting may:$\r$\n  - void your warranty;$\r$\n  - reduce the lifetime of your GPU, PSU or other components;$\r$\n  - cause instability, crashes, data loss or display corruption;$\r$\n  - overheat or damage hardware when used carelessly.$\r$\n$\r$\nYou use Arc Power at your own risk. The developer provides no warranty and accepts no liability for any damage resulting from its use.$\r$\n$\r$\nThis notice is shown once per install; the settings you apply with the tool are always your own responsibility."
  Pop $0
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
  ${NSD_CreateLabel} 0 0 100% 40u "Arc Power is installed. Choose the finishing actions below."
  Pop $0
  ${If} $legacyRegistrationRemoved == 1
    ${NSD_CreateLabel} 0 24u 100% 30u "An older Arc Power uninstall registration was removed. Its files outside this installation folder were left in place and can be deleted manually."
    Pop $0
  ${EndIf}
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 60u 100% 16u "Create a desktop shortcut"
  Pop $0
  ${NSD_SetState} $0 1
  StrCpy $desktopShortcutChecked 1
  ${NSD_OnClick} $0 finishPageDesktopCheckboxChanged
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 84u 100% 16u "Launch now"
  Pop $0
  ${NSD_SetState} $0 1
  StrCpy $launchNowChecked 1
  ${NSD_OnClick} $0 finishPageLaunchCheckboxChanged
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
; DPI-matched branding art.
;
; MUI calls MUI_CUSTOMFUNCTION_(UN)GUIINIT last inside .onGUIInit, after
; MUI_GUIINIT_OUTERDIALOG has copied the 100% header image into $PLUGINSDIR and
; after the welcome page's GUIInit has copied the 100% sidebar there. Both hooks
; replace those two files with the variant for the system DPI, then re-load the
; header at its natural size. No SetBrandingImage call here uses /RESIZETOFIT,
; and MUI itself is compiled with NoStretchNoCropNoAlign, so no bitmap is ever
; resampled.
;
; GetDpiForSystem exists on Windows 10 1607 and later. Its export is looked up
; first so an absent function cannot raise a plugin error; the fallback is
; GetDeviceCaps(GetDC(NULL), LOGPIXELSX) for older systems. A value below 96 DPI
; or above 480 returns before anything is replaced: the NoStretchNoCropNoAlign
; images MUI already loaded stay. Those are the frozen 150x57 header and 164x314
; sidebar, which are smaller than their control at 96 DPI and above - already
; 25x9 and 27x48 px short at 96 DPI, further off above it - so a failed probe
; shows a page-coloured band to the right of the header and below the sidebar
; instead of art that fills the control. That is not a stretched blit, but it
; is not "crisp" either: it is the accepted cost of failing closed rather than
; resampling.
;
; 96 is a deliberate floor. Windows offers nothing below 100% in Settings, and
; below 96 DPI the level-1 art is LARGER than its control, so the control would
; crop the art's right edge - including the accent strip - instead of showing a
; band. Refusing the probe below 96 keeps every failure mode a band.
; ---------------------------------------------------------------------------
!macro ARC_POWER_DPI_PROBE OUT
  StrCpy ${OUT} 0
  System::Call 'kernel32::GetModuleHandleW(w "user32.dll") p .r0'
  System::Call 'kernel32::GetProcAddress(p r0, m "GetDpiForSystem") p .r1'
  ${If} $1 != 0
    System::Call 'user32::GetDpiForSystem() i .r2'
  ${Else}
    StrCpy $2 0
  ${EndIf}
  ${If} $2 < 48
    System::Call 'user32::GetDC(p 0) p .r3'
    System::Call 'gdi32::GetDeviceCaps(p r3, i ${LOGPIXELSX}) i .r2'
    System::Call 'user32::ReleaseDC(p 0, p r3)'
  ${EndIf}
  StrCpy ${OUT} $2
!macroend

; One body, expanded once per binary: NSIS lets the uninstaller call only
; un.-prefixed functions, so both copies carry a distinct label suffix.
!macro ARC_POWER_ART_BODY SUFFIX
  InitPluginsDir
  !insertmacro ARC_POWER_DPI_PROBE $arcPowerDpi
  ${If} $arcPowerDpi < 96
  ${OrIf} $arcPowerDpi > 480
    Goto arc_power_art_done_${SUFFIX}
  ${EndIf}
  !insertmacro ARC_POWER_ART_SELECT $arcPowerDpi $arcPowerArtLevel
  ; MUI has already extracted its copies; replace them in place so every page
  ; that loads $PLUGINSDIR\modern-wizard.bmp picks up the same variant. Those are
  ; both welcome pages (installer and uninstaller) and the uninstaller's stock
  ; finish page (MUI_UNPAGE_FINISH). The installer's finish page is the custom
  ; page on dialog 1018 (finishPageCreate) and never loads the sidebar; what it
  ; shows above its text is the header reloaded by SetBrandingImage below.
  Delete "$PLUGINSDIR\modern-header.bmp"
  Delete "$PLUGINSDIR\modern-wizard.bmp"
  ; Levels are ordered by DPI, so the first that fits is the largest one the
  ; system has reached (ARC_POWER_ART_SELECT).
  ${If} $arcPowerArtLevel <= 1
    File "/oname=$PLUGINSDIR\modern-header.bmp" "${ARC_POWER_ART_LEVEL_1_HEADER}"
    File "/oname=$PLUGINSDIR\modern-wizard.bmp" "${ARC_POWER_ART_LEVEL_1_SIDEBAR}"
  ${ElseIf} $arcPowerArtLevel == 2
    File "/oname=$PLUGINSDIR\modern-header.bmp" "${ARC_POWER_ART_LEVEL_2_HEADER}"
    File "/oname=$PLUGINSDIR\modern-wizard.bmp" "${ARC_POWER_ART_LEVEL_2_SIDEBAR}"
  ${ElseIf} $arcPowerArtLevel == 3
    File "/oname=$PLUGINSDIR\modern-header.bmp" "${ARC_POWER_ART_LEVEL_3_HEADER}"
    File "/oname=$PLUGINSDIR\modern-wizard.bmp" "${ARC_POWER_ART_LEVEL_3_SIDEBAR}"
  ${ElseIf} $arcPowerArtLevel == 4
    File "/oname=$PLUGINSDIR\modern-header.bmp" "${ARC_POWER_ART_LEVEL_4_HEADER}"
    File "/oname=$PLUGINSDIR\modern-wizard.bmp" "${ARC_POWER_ART_LEVEL_4_SIDEBAR}"
  ${Else}
    File "/oname=$PLUGINSDIR\modern-header.bmp" "${ARC_POWER_ART_LEVEL_5_HEADER}"
    File "/oname=$PLUGINSDIR\modern-wizard.bmp" "${ARC_POWER_ART_LEVEL_5_SIDEBAR}"
  ${EndIf}
; Header: load the replaced file at its natural size.
  SetBrandingImage /IMGID=1046 "$PLUGINSDIR\modern-header.bmp"
  arc_power_art_done_${SUFFIX}:
!macroend

Function arcPowerDpiArt
  Push $0
  Push $1
  Push $2
  Push $3
  !insertmacro ARC_POWER_ART_BODY install
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

Function un.arcPowerDpiArt
  Push $0
  Push $1
  Push $2
  Push $3
  !insertmacro ARC_POWER_ART_BODY uninstall
  Pop $3
  Pop $2
  Pop $1
  Pop $0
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
; Disposable current-user cache.
;
; $APPDATA follows SetShellVarContext (NSIS documentation section 4.2.3):
; under "all" it resolves to C:\ProgramData, where Arc Power never writes a
; cache, so a purge there is a silent no-op. Both the install and the uninstall
; purge call the same code so they cannot drift apart: it switches to the
; current user, deletes, then restores "all" immediately. Everything after a
; purge that depends on the per-machine context - $SMPROGRAMS, $DESKTOP and the
; all-users logic - sees the restored context. %APPDATA%\ArcPowerTauriCache is
; WebView2 user data and is deliberately outside this purge.
;
; The folder is disposable, but it names a path the user controls and this setup
; runs as administrator: a plain `RMDir /r` would follow a junction or symlink
; planted anywhere inside it and delete an arbitrary target with elevated
; rights. The deletion is therefore a checked recursive walk that tests
; GetFileAttributesW & 0x400 on every entry at every depth before it descends,
; and whose depth is capped. Masking the attribute word is the whole test, so an
; absent or unreadable entry (INVALID_FILE_ATTRIBUTES, 0xFFFFFFFF, keeps the
; 0x400 bit set) is skipped too.
;
; Residual limit, stated rather than implied away: the attribute is read
; immediately before the delete, so a reparse point swapped in between the check
; and the delete (a time-of-check/time-of-use race) is still followed. NSIS has
; no handle-based delete that closes that window. What the walk does defeat is
; the junction a normal user can plant ahead of an elevated run, at any depth
; including the root, which is tested before the walk starts.
;
; The root itself is only removed with a plain RMDir, so it disappears only when
; it is empty: a skipped link, an over-deep tree or a locked file leaves it in
; place.
; ---------------------------------------------------------------------------
; One checked recursive delete, expanded once per section.
;
; NSIS only lets the uninstaller call functions whose name starts with "un."
; ("Call must be used with function names starting with "un." in the uninstall
; section"), and the uninstaller binary contains only those functions, so a
; shared non-"un." helper cannot be reached from the uninstall section. The body
; is therefore a macro expanded once per copy; each copy carries its own label
; suffix and recurses into itself with a self-Call.
;
; Call ${FUNC} with the depth pushed first and the folder second. It empties the
; folder: every entry at every level is attribute-tested before it is touched,
; 0x400 (a reparse point) is skipped instead of followed, a file is deleted, and
; a folder is emptied by recursion and then removed with a plain RMDir that
; fails harmlessly unless the recursion left it empty.
!macro ARC_POWER_PURGE_TREE_IMPL SUFFIX FUNC
  Function ${FUNC}
    Pop $R0
    Pop $R1
    Push $0
    Push $1
    Push $2
    Push $3
    ; Depth cap. Arc Power's own shape is three levels; a tree deeper than
    ; ARC_POWER_PURGE_DEPTH_CAP is left in place instead of walked.
    IntCmp $R1 ${ARC_POWER_PURGE_DEPTH_CAP} arc_power_tree_${SUFFIX}_done arc_power_tree_${SUFFIX}_scan arc_power_tree_${SUFFIX}_done
  arc_power_tree_${SUFFIX}_scan:
    ClearErrors
    FindFirst $0 $1 "$R0\*"
    IfErrors arc_power_tree_${SUFFIX}_done
  arc_power_tree_${SUFFIX}_loop:
    StrCmp $1 "" arc_power_tree_${SUFFIX}_close
    StrCmp $1 "." arc_power_tree_${SUFFIX}_next
    StrCmp $1 ".." arc_power_tree_${SUFFIX}_next
    System::Call 'kernel32::GetFileAttributesW(w "$R0\$1") i .r2'
    StrCpy $3 $2
    IntOp $2 $2 & 0x400
    ${If} $2 != 0
      Goto arc_power_tree_${SUFFIX}_next
    ${EndIf}
    IntOp $3 $3 & 0x10
    ${If} $3 == 0
      Delete "$R0\$1"
      Goto arc_power_tree_${SUFFIX}_next
    ${EndIf}
    ; A folder: empty it one level down, then drop it only if that left it
    ; empty. $R0 and $R1 are this call's parameters, so they are saved around
    ; the recursion; $0 and $1 are saved by the callee itself.
    Push $R0
    Push $R1
    IntOp $2 $R1 + 1
    Push $2
    Push "$R0\$1"
    Call ${FUNC}
    Pop $R1
    Pop $R0
    RMDir "$R0\$1"
  arc_power_tree_${SUFFIX}_next:
    FindNext $0 $1
    Goto arc_power_tree_${SUFFIX}_loop
  arc_power_tree_${SUFFIX}_close:
    FindClose $0
  arc_power_tree_${SUFFIX}_done:
    Pop $3
    Pop $2
    Pop $1
    Pop $0
  FunctionEnd
!macroend

; The purge itself: current-user context, a reparse point at the root skips the
; whole purge, then the checked walk and the empty-root removal.
!macro ARC_POWER_PURGE_USER_CACHE_IMPL FUNC CALLNAME
  Function ${CALLNAME}
    Push $0
    SetShellVarContext current
    ${If} $APPDATA != ""
      System::Call 'kernel32::GetFileAttributesW(w "$APPDATA\ArcPowerCache") i .r0'
      IntOp $0 $0 & 0x400
      ${If} $0 == 0
        Push 0
        Push "$APPDATA\ArcPowerCache"
        Call ${FUNC}
        ; Plain RMDir: only an emptied folder disappears.
        RMDir "$APPDATA\ArcPowerCache"
      ${EndIf}
    ${EndIf}
    SetShellVarContext all
    Pop $0
  FunctionEnd
!macroend

!define ARC_POWER_PURGE_DEPTH_CAP 32

!insertmacro ARC_POWER_PURGE_TREE_IMPL cache arcPowerPurgeTree
!insertmacro ARC_POWER_PURGE_TREE_IMPL uncache un.arcPowerPurgeTree
!insertmacro ARC_POWER_PURGE_USER_CACHE_IMPL arcPowerPurgeTree arcPowerPurgeUserCache
!insertmacro ARC_POWER_PURGE_USER_CACHE_IMPL un.arcPowerPurgeTree un.arcPowerPurgeUserCache

; ---------------------------------------------------------------------------
; Installer section.
; ---------------------------------------------------------------------------
Section "Install"
  SetShellVarContext all
  SetRegView 64

  ; The cache is disposable; durable %APPDATA%\ArcPower profiles are not.
  Call arcPowerPurgeUserCache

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
  ; $LOCALAPPDATA follows SetShellVarContext exactly like $APPDATA: under "all"
  ; it does not resolve to the user's profile, so the 1.4.0 per-user spelling
  ; can never match there. Switch for that spelling and the two comparisons, and
  ; restore "all" on both paths before any other work runs. The HKCU delete is a
  ; registry operation on the elevating account and stays outside the region.
  SetShellVarContext current
  Push "$LOCALAPPDATA\Programs\Arc Power"
  Call arcPowerNormalizeInstallLocation
  Pop $3
  StrCmp $1 $2 install_legacy_registration_remove
  StrCmp $1 $3 install_legacy_registration_remove
  SetShellVarContext all
  Goto install_legacy_registration_done
  install_legacy_registration_remove:
    SetShellVarContext all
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
  WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "Arc Power ~ Yams"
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
!insertmacro MUI_UNPAGE_WELCOME

UninstPage custom un.uninstallOptionsPageCreate un.uninstallOptionsPageLeave

!insertmacro MUI_UNPAGE_INSTFILES

; The stock uninstaller finish text ends "Click Finish to close Setup"
; ($(MUI_UNTEXT_FINISH_INFO_TEXT)). MUI2 has no uninstaller-only text define, so
; this uses the shared MUI_FINISHPAGE_TEXT; the installer's finish page here is
; custom (finishPageCreate), so the define only reaches the uninstaller.
!define MUI_FINISHPAGE_TEXT "$(^NameDA) has been uninstalled from your computer.$\r$\n$\r$\nClick Finish to close this wizard."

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
  ${NSD_CreateLabel} 0 0 100% 48u "Arc Power will be removed from this computer. Your settings and profiles are kept unless you choose to remove them below."
  Pop $1
  nsDialogs::CreateControl "Button" "0x50010003" "0" 0 56u 100% 18u "Also remove my settings and profiles"
  Pop $unRemoveDataCheckbox
  ${NSD_SetState} $unRemoveDataCheckbox 0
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

; Ask the installed app for the profile-cleanup decision.
;
; A reparse point at the profile root would redirect the enumeration below it,
; so that is refused here before the app is asked: the walk cannot be trusted to
; stay inside a folder that is itself a link.
;
; The delete/keep policy lives in src-tauri/src/native_uninstall_policy.rs and is
; reached through the app's headless mode:
;
;   "Arc Power.exe" --plan-profile-cleanup "<profile folder>"
;
; The folder is passed explicitly. This process is elevated, so the child runs as
; the elevating account; it must not work out %APPDATA% for itself, and the
; caller must say which folder it means.
;
; Only the whole token DELETE with exit 0 permits the cleanup (StrCmp is
; case-insensitive, so "delete" is the same token). Everything else
; keeps the settings, because each of these is a doubt the policy resolves to
; "keep": a missing image, an nsExec "error"/"timeout", a non-zero exit, empty
; output, a trailing or extra character, or a different token. The app writes
; the token with no newline on purpose; do not add one to its output.
;
; $R0 out: 1 keeps the settings, 0 allows the cleanup. Scratch: $0, $1, $R9.
Function un.ProfileCleanupDecision
  ; Only un.RemoveProfileChildren calls this, and that caller owns the
  ; current-user region and restores "all". Selecting "current" here keeps this
  ; block's own shell paths honest for the static context check; it deliberately
  ; does not restore, because the caller restores.
  SetShellVarContext current
  StrCpy $R0 1
  ${If} $APPDATA == ""
    Return
  ${EndIf}
  System::Call 'kernel32::GetFileAttributesW(w "$APPDATA\ArcPower") i .r0'
  IntOp $0 $0 & 0x400
  ${If} $0 != 0
    Return
  ${EndIf}
  StrCpy $R9 "$INSTDIR\Arc Power.exe"
  ${IfNot} ${FileExists} "$R9"
    Return
  ${EndIf}
  ; ExecToStack pops the return value first, then the captured stdout. The
  ; quoting keeps a path with spaces one argument; /TIMEOUT terminates a child
  ; that hangs without answering.
  nsExec::ExecToStack /TIMEOUT=20000 '"$R9" --plan-profile-cleanup "$APPDATA\ArcPower"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    Return
  ${EndIf}
  StrCmp $1 "DELETE" 0 +2
    StrCpy $R0 0
  Return
FunctionEnd
; Delete direct children of %APPDATA%\ArcPower except the generated keep-list
; (recording.json, runtime-version.json, TuningQuarantine). The profile root
; itself is never removed.
;
; The delete/keep decision is not made here: un.ProfileCleanupDecision asks the
; installed app, so the Rust policy is the only implementation and the opt-in
; checkbox can never delete more than it allows. Each child then goes through
; the same checked recursive walk as the cache purge, so a junction planted at
; any depth is skipped instead of followed.
Function un.RemoveProfileChildren
  ; un.onInit selects the all-users context, where $APPDATA is C:\ProgramData.
  ; The decision and the deletions below both address the current user's
  ; profile, so this function owns the region: enter "current", do the work, and
  ; restore "all" on the single exit at the end. Every early exit below is a Goto
  ; to that exit, never a Return, so no path can leave the wrong context behind.
  SetShellVarContext current
  ${If} $APPDATA == ""
    Goto un_profile_restore_context
  ${EndIf}
  ; Save the caller's scratch registers before the decision call: that callee
  ; documents $0, $1 and $R9 as its own scratch, so saving them afterwards would
  ; keep the clobbered values. $R9 alone is not preserved: nothing reads it later.
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  Call un.ProfileCleanupDecision
  ${If} $R0 == 1
    IfSilent un_profile_cleanup_kept
    MessageBox MB_OK|MB_ICONINFORMATION "Arc Power kept your settings and profiles because removal could not be confirmed as safe. Nothing was removed. If your recordings folder is inside the Arc Power settings folder, move it somewhere else, then run the uninstaller again."
    un_profile_cleanup_kept:
    Goto un_profile_restore_pushes
  ${EndIf}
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
    ; Never touch a junction or symlink at this level; the walk below re-tests
    ; every entry it descends into, so depth does not weaken the check.
    System::Call 'kernel32::GetFileAttributesW(w "$APPDATA\ArcPower\$1") i .r3'
    StrCpy $4 $3
    IntOp $3 $3 & 0x400
    ${If} $3 != 0
      Goto un_profile_next
    ${EndIf}
    IntOp $4 $4 & 0x10
    ${If} $4 == 0
      Delete "$APPDATA\ArcPower\$1"
      Goto un_profile_next
    ${EndIf}
    ; A folder: empty it with the checked walk, then drop it only if empty.
    ; $1 is preserved across the call, so the entry name is still valid here.
    Push 1
    Push "$APPDATA\ArcPower\$1"
    Call un.arcPowerPurgeTree
    RMDir "$APPDATA\ArcPower\$1"
    un_profile_next:
    FindNext $0 $1
    Goto un_profile_loop
  un_profile_done:
  FindClose $0
  un_profile_restore_pushes:
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
  un_profile_restore_context:
  SetShellVarContext all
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
  Call un.arcPowerPurgeUserCache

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