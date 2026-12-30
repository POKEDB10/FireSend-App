; What the setup and the uninstaller of FireSend clean up (used by installer.nsi).
!define ASSETS "${__FILEDIR__}"

; What versions up to 0.3.1 and updates of portable copies put next to the program.
!macro OldNames un
  Delete "$INSTDIR\firesend_desktop.old.exe"
  Delete "$INSTDIR\firesend_desktop.exe.firesend-old"
  Delete "$INSTDIR\firesend.exe.firesend-old"
  Delete "$INSTDIR\uninstall.exe.firesend-old"
  Delete "$INSTDIR\FireSend Desktop.old.exe"
  Delete "$INSTDIR\FireSend Desktop.exe"
  Delete "$INSTDIR\heavy_stress_bench.exe"
  Delete "$INSTDIR\measure_agent_handles.exe"
  Delete "$INSTDIR\phase1_bench.exe"
  Delete "$INSTDIR\recovery_probe.exe"
  Delete "$INSTDIR\transfer_bench.exe"
  Delete "$INSTDIR\resources\updater-config.example.json"
  Delete "$INSTDIR\resources\updater-config.json"
  RMDir "$INSTDIR\resources" ; only when it is empty
  !insertmacro HasLink "${un}" "$INSTDIR\.webview2-fixed-runtime"
  ${If} $0 = 0
    RMDir /r "$INSTDIR\.webview2-fixed-runtime"
  ${EndIf}
!macroend
!macro NSIS_HOOK_PREINSTALL
  ; $INSTDIR can be a folder with other things in it: only names that are FireSend's own.
  ; Some of them others use, too, so only in a folder where FireSend already is.
  ${If} $Installed = 1
    !insertmacro OldNames ""
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro OldNames "un."
  ; Setups that updates have downloaded: <name>-<version>-updater-<random>. The fixed start of the name stays in each line.
  FindFirst $1 $2 "$TEMP\${PRODUCTNAME}-*-updater-*"
  ${DoWhile} $2 != ""
    StrLen $3 "${PRODUCTNAME}-"
    StrCpy $3 $2 "" $3
    Delete "$TEMP\${PRODUCTNAME}-$3\${PRODUCTNAME}-*-installer.exe"
    RMDir "$TEMP\${PRODUCTNAME}-$3"
    FindNext $1 $2
  ${Loop}
  FindClose $1
  ; Settings, profiles and history: installer.nsi has settled whether they go.
  ${If} $DeleteAppDataCheckboxState = 1
    ; 1. Delete all AppData & LocalAppData folders (including WebView2 EBWebView)
    !insertmacro HasLink "un." "$APPDATA\${BUNDLEID}"
    ${If} $0 = 0
      RMDir /r "$APPDATA\${BUNDLEID}"
    ${EndIf}
    !insertmacro HasLink "un." "$LOCALAPPDATA\FireSendDesktop"
    ${If} $0 = 0
      RMDir /r "$LOCALAPPDATA\FireSendDesktop"
    ${EndIf}
    !insertmacro HasLink "un." "$LOCALAPPDATA\${BUNDLEID}"
    ${If} $0 = 0
      RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
    ${EndIf}

    ; 2. Delete temporary files
    Delete "$LOCALAPPDATA\Temp\FireSend Desktop*.log"
    Delete "$LOCALAPPDATA\Temp\FireSend*.tmp"
    Delete "$LOCALAPPDATA\Temp\firesend*.tmp"
    Delete "$TEMP\.firesend-archive-*"
    FindFirst $1 $2 "$TEMP\.firesend-archive-dir-*"
    ${DoWhile} $2 != ""
      StrLen $3 ".firesend-archive-dir-"
      StrCpy $3 $2 "" $3
      !insertmacro HasLink "un." "$TEMP\.firesend-archive-dir-$3"
      ${If} $0 = 0
        RMDir /r "$TEMP\.firesend-archive-dir-$3"
      ${EndIf}
      FindNext $1 $2
    ${Loop}
    FindClose $1

    ; 3. Start with Windows, as old versions wrote it. Links and link handlers: installer.nsi, only those that lead here.
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "FireSendDesktop"

    ; 4. The database of versions up to 0.3.1; what else is in that folder is not ours
    !insertmacro HasLink "un." "$INSTDIR\data" ; leads somewhere else: not ours to delete there
    ${If} $0 = 0
    ${AndIf} ${FileExists} "$INSTDIR\data\firesend-desktop.sqlite"
      Delete "$INSTDIR\data\firesend-desktop.sqlite"
      Delete "$INSTDIR\data\firesend-desktop.sqlite-wal"
      Delete "$INSTDIR\data\firesend-desktop.sqlite-shm"
      !insertmacro HasLink "un." "$INSTDIR\data\viewer_cache"
      ${If} $0 = 0
        RMDir /r "$INSTDIR\data\viewer_cache"
      ${EndIf}
      RMDir "$INSTDIR\data"
    ${EndIf}
  ${EndIf}
  RMDir "$INSTDIR"
!macroend
