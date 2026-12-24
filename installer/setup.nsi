; razer-tray setup wizard (NSIS 2.51)
;
; One package that installs everything:
;   - razer-tray.exe (the tray app) into %LOCALAPPDATA%\Programs\razer-tray
;   - Equalizer APO (bundled, silent) so the equalizer presets work
;   - the EQ base config + flat preset in Equalizer APO's config folder
;   - desktop / start-menu shortcuts and run-at-startup
;
; Requires admin (RequestExecutionLevel admin): Equalizer APO installs into
; Program Files and the live-reload registry key lives under HKLM.
;
; Build: see build.ps1 in this folder.

!include "MUI2.nsh"

; Blue three-snake mark for the installer exe, wizard pages and uninstaller.
; Shortcuts inherit it from razer-tray.exe (icon resource embedded via build.rs).
Icon "..\assets\icon.ico"
!define MUI_ICON "..\assets\icon.ico"
!define MUI_UNICON "..\assets\icon.ico"

Name "razer-tray"
OutFile "..\dist\razer-tray-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\razer-tray"
RequestExecutionLevel admin

VIProductVersion "1.1.0.0"
VIAddVersionKey "ProductName" "razer-tray"
VIAddVersionKey "ProductVersion" "1.1.0.0"
VIAddVersionKey "FileVersion" "1.1.0.0"
VIAddVersionKey "FileDescription" "razer-tray setup (Razer tray app + Equalizer APO)"
VIAddVersionKey "LegalCopyright" "MIT"
VIAddVersionKey "Comments" "Bundles Equalizer APO (sourceforge.net/projects/equalizerapo)"

; Equalizer APO install locations (the x64 build lands in "Program Files").
!define APO_X64 "C:\Program Files\EqualizerAPO"
!define APO_X86 "C:\Program Files (x86)\EqualizerAPO"

Var APOROOT
Var CFGDIR

!define MUI_WELCOMEPAGE_TEXT "This wizard installs razer-tray, a small tray app for your Razer devices, together with Equalizer APO so the equalizer presets in the tray menu actually work.$\r$\n$\r$\nClick Next to continue."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Install" SecMain

    ; ------------------------------------------------------------------
    ; 1. Helper + tray app
    ; ------------------------------------------------------------------
    SetOutPath "$INSTDIR"
    File "/oname=$INSTDIR\rt-helper.exe" "assets\helper.exe"

    ; Stop a running instance so its exe is not locked when we overwrite it.
    ExecWait '"$INSTDIR\rt-helper.exe" kill-tray'

    File "..\target\release\razer-tray.exe"

    ; ------------------------------------------------------------------
    ; 2. Equalizer APO: reuse an existing install, else install the
    ;    bundled copy silently. $APOROOT ends up empty if not installed.
    ; ------------------------------------------------------------------
    StrCpy $APOROOT ""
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
        MessageBox MB_OK|MB_ICONEXCLAMATION "Equalizer APO could not be installed. razer-tray itself is still installed, but the equalizer will not work until Equalizer APO is installed manually (sourceforge.net/projects/equalizerapo)."
        StrCpy $APOROOT ""

    apo_done:

    ; ------------------------------------------------------------------
    ; 3. Shortcuts + run at startup (always, even without Equalizer APO)
    ; ------------------------------------------------------------------
    CreateShortcut "$DESKTOP\razer-tray.lnk" "$INSTDIR\razer-tray.exe" "" "$INSTDIR"
    CreateShortcut "$SMPROGRAMS\razer-tray.lnk" "$INSTDIR\razer-tray.exe" "" "$INSTDIR"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "razer-tray" "$INSTDIR\razer-tray.exe"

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
        Delete "$CFGDIR\config.txt.pre-razer-tray.bak"
        Rename "$CFGDIR\config.txt" "$CFGDIR\config.txt.pre-razer-tray.bak"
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
        MessageBox MB_OK|MB_ICONINFORMATION "Equalizer APO's Device Selector should now be open.$\n$\n1. Tick the box next to your speaker (for example 'Speakers (Mako X)').$\n2. Close the Device Selector window.$\n3. Click OK here.$\n$\nThis one-time tick is what makes Windows run audio through the equalizer. It stays ticked across reboots."
        ; Restart the audio service so the freshly attached APO is picked up.
        ExecWait '"$INSTDIR\rt-helper.exe" restart-audio'
    ds_end:

    eq_skip:

    ; ------------------------------------------------------------------
    ; 5. Launch the tray (via explorer so it runs at normal integrity)
    ; ------------------------------------------------------------------
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\razer-tray.exe"'

    ; ------------------------------------------------------------------
    ; 6. Uninstaller + Programs and Features entry
    ; ------------------------------------------------------------------
    WriteUninstaller "$INSTDIR\Uninstall razer-tray.exe"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\razer-tray" "DisplayName" "razer-tray"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\razer-tray" "DisplayVersion" "1.1.0.0"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\razer-tray" "Publisher" "razer-tray"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\razer-tray" "InstallLocation" "$INSTDIR"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\razer-tray" "DisplayIcon" "$INSTDIR\razer-tray.exe"
    WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\razer-tray" "UninstallString" '"$INSTDIR\Uninstall razer-tray.exe"'

SectionEnd

Section "Uninstall"
    ExecWait '"$INSTDIR\rt-helper.exe" kill-tray'
    Delete "$DESKTOP\razer-tray.lnk"
    Delete "$SMPROGRAMS\razer-tray.lnk"
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "razer-tray"
    DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\razer-tray"
    Delete "$INSTDIR\razer-tray.exe"
    Delete "$INSTDIR\rt-helper.exe"
    RMDir "$INSTDIR"
    ; Equalizer APO and its config are intentionally left in place; remove
    ; them from "Apps & features" / "Add or remove programs" if unwanted.
SectionEnd