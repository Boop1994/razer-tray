; snake setup wizard (NSIS 2.51)
;
; One package that installs everything:
;   - snake.exe (the tray app) into %LOCALAPPDATA%\Programs\snake
;   - Equalizer APO (bundled, silent) so the equalizer presets work
;   - the EQ base config + flat preset in Equalizer APO's config folder
;   - desktop / start-menu shortcuts and run-at-startup
;
; Requires admin (RequestExecutionLevel admin): Equalizer APO installs into
; Program Files and the live-reload registry key lives under HKLM.
;
; Build: see build.ps1 in this folder.

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "nsDialogs.nsh"

; Blue three-snake mark for the installer exe, wizard pages and uninstaller.
; Shortcuts inherit it from snake.exe (icon resource embedded via build.rs).
Icon "..\assets\icon.ico"
!define MUI_ICON "..\assets\icon.ico"
!define MUI_UNICON "..\assets\icon.ico"

Name "Snake"
OutFile "..\dist\snake-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\snake"
RequestExecutionLevel admin

VIProductVersion "1.5.0.0"
VIAddVersionKey "ProductName" "Snake"
VIAddVersionKey "ProductVersion" "1.5.0.0"
VIAddVersionKey "FileVersion" "1.5.0.0"
VIAddVersionKey "FileDescription" "Snake setup (tray app for Razer devices + Equalizer APO)"
VIAddVersionKey "LegalCopyright" "MIT"
VIAddVersionKey "Comments" "Bundles Equalizer APO (sourceforge.net/projects/equalizerapo)"

; Equalizer APO install locations (the x64 build lands in "Program Files").
!define APO_X64 "C:\Program Files\EqualizerAPO"
!define APO_X86 "C:\Program Files (x86)\EqualizerAPO"

Var APOROOT
Var CFGDIR
Var INSTALL_APO
Var DIALOG_APO_CHECK
Var USE_GUI
Var DIALOG_GUI_RADIO
Var DIALOG_GUI_TRAY

!define MUI_WELCOMEPAGE_TEXT "This wizard installs snake, a small tray app for your Razer devices.$\r$\n$\r$\nOn the next screen you can choose whether to also install the bundled Equalizer APO audio engine - it is only needed for the Equalizer presets in the tray menu.$\r$\n$\r$\nClick Next to continue."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
Page custom APOOptionsPage APOOptionsPageLeave
Page custom GuiChoicePage GuiChoicePageLeave
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; ------------------------------------------------------------------
; Optional-components page: the bundled Equalizer APO audio engine is
; only needed for the equalizer presets, so make it a user choice.
; ------------------------------------------------------------------
Function APOOptionsPage
    !insertmacro MUI_HEADER_TEXT "Optional components" "Equalizer APO (audio engine for the tray's Equalizer presets)"
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        Abort
    ${EndIf}
    ${NSD_CreateCheckbox} 0 8u 100% 14u "Install Equalizer APO (bundled, silent) so the Equalizer presets work"
    Pop $DIALOG_APO_CHECK
    ${NSD_SetState} $DIALOG_APO_CHECK ${BST_CHECKED}
    nsDialogs::Show
FunctionEnd

Function APOOptionsPageLeave
    ${NSD_GetState} $DIALOG_APO_CHECK $0
    ${If} $0 == ${BST_CHECKED}
        StrCpy $INSTALL_APO "1"
    ${Else}
        StrCpy $INSTALL_APO "0"
    ${EndIf}
FunctionEnd

; ------------------------------------------------------------------
; Interface page: full control window (GUI) vs menu-only tray. The
; choice is persisted as "gui = true/false" in the user's config.toml
; by the helper (NSIS cannot edit the file safely while it may not
; exist yet).
; ------------------------------------------------------------------
Function GuiChoicePage
    !insertmacro MUI_HEADER_TEXT "Choose your interface" "How should the tray app behave when you left-click its icon?"
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        Abort
    ${EndIf}
    ${NSD_CreateRadioButton} 0 8u 100% 14u "With control window (GUI) - left-click opens sliders and dropdowns for everything (recommended)"
    Pop $DIALOG_GUI_RADIO
    ${NSD_CreateRadioButton} 0 30u 100% 14u "Tray only - left-click shows the quick menu"
    Pop $DIALOG_GUI_TRAY
    ${NSD_SetState} $DIALOG_GUI_RADIO ${BST_CHECKED}
    nsDialogs::Show
FunctionEnd

Function GuiChoicePageLeave
    ${NSD_GetState} $DIALOG_GUI_RADIO $0
    ${If} $0 == ${BST_CHECKED}
        StrCpy $USE_GUI "1"
    ${Else}
        StrCpy $USE_GUI "0"
    ${EndIf}
FunctionEnd

Section "Install" SecMain

    ; ------------------------------------------------------------------
    ; 1. Helper + tray app
    ; ------------------------------------------------------------------
    SetOutPath "$INSTDIR"
    File "/oname=$INSTDIR\rt-helper.exe" "assets\helper.exe"

    ; Stop a running instance so its exe is not locked when we overwrite it.
    ExecWait '"$INSTDIR\rt-helper.exe" kill-tray'

    File "..\target\release\snake.exe"

    ; The WebView2 GUI imports WebView2Loader.dll (shipped with the app;
    ; the Edge runtime itself is preinstalled on Windows 11).
    File "assets\WebView2Loader.dll"

    ; Persist the interface choice from the wizard into the user's config.
    ; Silent installs skip the page, so only an explicit "0" means tray-only.
    ${If} $USE_GUI == "0"
    ExecWait '"$INSTDIR\rt-helper.exe" set-cfg gui false'
    ${Else}
    ExecWait '"$INSTDIR\rt-helper.exe" set-cfg gui true'
    ${EndIf}

    ; ------------------------------------------------------------------
    ; 2. Equalizer APO: reuse an existing install, else install the
    ;    bundled copy silently. $APOROOT ends up empty if not installed.
    ; ------------------------------------------------------------------
    StrCpy $APOROOT ""
    ${If} $INSTALL_APO == "1"
    ExecWait '"$INSTDIR\rt-helper.exe" path-exists "${APO_X64}"'
    IfFileExists "$TEMP\rt-marker" apo_have_x64 apo_try_x86

    apo_try_x86:
    ExecWait '"$INSTDIR\rt-helper.exe" path-exists "${APO_X86}"'
    IfFileExists "$TEMP\rt-marker" apo_have_x86 apo_install

    apo_have_x64:
    StrCpy $APOROOT "${APO_X64}"
    Goto apo_done

    apo_have_x86:
    StrCpy $APOROOT "${APO_X86}"
    Goto apo_done

    apo_install:
        File "/oname=$TEMP\eqapo.exe" "assets\EqualizerAPO-x64-1.4.2.exe"
        ExecWait '"$TEMP\eqapo.exe" /S'
        Delete "$TEMP\eqapo.exe"
        ; Verify where it actually landed.
        ExecWait '"$INSTDIR\rt-helper.exe" path-exists "${APO_X64}"'
        IfFileExists "$TEMP\rt-marker" apo_got_x64 apo_got_x86
        apo_got_x64:
        StrCpy $APOROOT "${APO_X64}"
        Goto apo_done
        apo_got_x86:
        ExecWait '"$INSTDIR\rt-helper.exe" path-exists "${APO_X86}"'
        IfFileExists "$TEMP\rt-marker" apo_set_x86 apo_missing
        apo_set_x86:
        StrCpy $APOROOT "${APO_X86}"
        Goto apo_done
        apo_missing:
        MessageBox MB_OK|MB_ICONEXCLAMATION "Equalizer APO could not be installed. snake itself is still installed, but the equalizer will not work until Equalizer APO is installed manually (sourceforge.net/projects/equalizerapo)."
        StrCpy $APOROOT ""

    apo_done:
    ${EndIf}

    ; ------------------------------------------------------------------
    ; 3. Shortcuts + run at startup (always, even without Equalizer APO)
    ; ------------------------------------------------------------------
    ; iconfile must be the EXE — passing the install FOLDER makes Explorer
    ; fall back to the generic blank icon (user report 2026-12-29)
    CreateShortcut "$DESKTOP\snake.lnk" "$INSTDIR\snake.exe" "" "$INSTDIR\snake.exe"
    CreateShortcut "$SMPROGRAMS\snake.lnk" "$INSTDIR\snake.exe" "" "$INSTDIR\snake.exe"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "snake" "$INSTDIR\snake.exe"
    ; v1.5 rebrand: drop the old name's autostart + shortcuts so only Snake runs.
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "razer-tray"
    Delete "$DESKTOP\razer-tray.lnk"
    Delete "$SMPROGRAMS\razer-tray.lnk"

    ; ------------------------------------------------------------------
    ; 4. Equalizer APO wiring (skipped when APO is absent)
    ; ------------------------------------------------------------------
    StrCmp $APOROOT "" eq_skip

    ; Config folder: Equalizer APO records it in the registry; fall back to
    ; <APO root>\config (mirrors what the tray app does at runtime).
    ReadRegStr $CFGDIR HKLM "SOFTWARE\EqualizerAPO" "ConfigPath"
    IfErrors cfg_fallback
    ExecWait '"$INSTDIR\rt-helper.exe" path-exists "$CFGDIR"'
    IfFileExists "$TEMP\rt-marker" cfg_regok cfg_fallback
    cfg_regok:
    Goto cfg_resolve_done
    cfg_fallback:
    StrCpy $CFGDIR "$APOROOT\config"
    cfg_resolve_done:

    ; The tray app (running un-elevated) must be able to rewrite preset.txt.
    ; The helper resolves the current user itself (NSIS has no $USERNAME).
    CreateDirectory "$CFGDIR"
    ExecWait '"$INSTDIR\rt-helper.exe" acl-config "$CFGDIR"'

    ; Keep a backup of a config.txt that is not ours.
    IfFileExists "$CFGDIR\config.txt" cfg_backup cfg_nobackup
    cfg_backup:
        Delete "$CFGDIR\config.txt.pre-snake.bak"
        Rename "$CFGDIR\config.txt" "$CFGDIR\config.txt.pre-snake.bak"
    cfg_nobackup:

    ; Base config + the flat preset (same bytes the tray app would write).
    File "/oname=$CFGDIR\config.txt" "assets\config.txt"
    File "/oname=$CFGDIR\preset.txt" "assets\preset.txt"

    ; Live-reload watch: Equalizer APO monitors this HKLM value (audiodg.exe
    ; runs as a service and cannot see the user's HKCU, hence HKLM). Created
    ; by the 64-bit helper so the key lands in the real HKLM\SOFTWARE view the
    ; tray app and audiodg.exe actually use (a 32-bit WriteRegDWord here would
    ; be redirected into WOW6432Node and never seen).
    ExecWait '"$INSTDIR\rt-helper.exe" reload-key'
    ExecWait '"$INSTDIR\rt-helper.exe" acl-registry'

    ; One-time device attach: DeviceSelector needs a manual tick per playback
    ; device. Launch it and walk the user through it.
    ExecWait '"$INSTDIR\rt-helper.exe" launch-ds "$APOROOT"'
    IfFileExists "$TEMP\rt-marker" ds_prompt ds_end
    ds_prompt:
        Delete "$TEMP\rt-marker"
        MessageBox MB_OK|MB_ICONINFORMATION "Equalizer APO's Device Selector should now be open.$\n$\n1. Tick the box next to the device your audio plays through - any speaker or headphones, any brand (for example 'Speakers (Mako X)').$\n2. Close the Device Selector window.$\n3. Click OK here.$\n$\nThis one-time tick is what makes Windows run audio through the equalizer. It stays ticked across reboots."
        ; Restart the audio service so the freshly attached APO is picked up.
        ExecWait '"$INSTDIR\rt-helper.exe" restart-audio'
    ds_end:

    eq_skip:

    ; ------------------------------------------------------------------
    ; 5. Launch the tray (via explorer so it runs at normal integrity)
    ; ------------------------------------------------------------------
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\snake.exe"'

    ; ------------------------------------------------------------------
    ; 6. Uninstaller + Programs and Features entry
    ; ------------------------------------------------------------------
    WriteUninstaller "$INSTDIR\Uninstall snake.exe"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\snake" "DisplayName" "snake"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\snake" "DisplayVersion" "1.5.0.0"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\snake" "Publisher" "snake"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\snake" "InstallLocation" "$INSTDIR"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\snake" "DisplayIcon" "$INSTDIR\snake.exe"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\snake" "UninstallString" '"$INSTDIR\Uninstall snake.exe"'

SectionEnd

Section "Uninstall"
    ExecWait '"$INSTDIR\rt-helper.exe" kill-tray'
    Delete "$DESKTOP\snake.lnk"
    Delete "$SMPROGRAMS\snake.lnk"
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "snake"
    DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\snake"
    Delete "$INSTDIR\snake.exe"
    Delete "$INSTDIR\WebView2Loader.dll"
    Delete "$INSTDIR\rt-helper.exe"
    RMDir "$INSTDIR"
    ; Equalizer APO and its config are intentionally left in place; remove
    ; them from "Apps & features" / "Add or remove programs" if unwanted.
SectionEnd