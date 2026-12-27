; HiChat! - NSIS extension of the Tauri shell's installer.
;
; The program needs Microsoft's WebView2 runtime. Windows 11 has it; a
; Windows 10 without it gets it here, before anything of an installed HiChat
; is touched. scripts/build-tauri-installer.mjs puts Microsoft's bootstrapper,
; whose signature it has checked, at the path in WEBVIEW2_BOOTSTRAPPER.

!define WEBVIEW2_CLIENT "Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

; The version in $0, or nothing.
!macro findWebView2
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\${WEBVIEW2_CLIENT}" "pv"
  ${If} $0 == ""
    ReadRegStr $0 HKLM "SOFTWARE\${WEBVIEW2_CLIENT}" "pv"
  ${EndIf}
  ${If} $0 == ""
    ReadRegStr $0 HKCU "Software\${WEBVIEW2_CLIENT}" "pv"
  ${EndIf}
  ; What an uninstalled runtime leaves behind.
  ${If} $0 == "0.0.0.0"
    StrCpy $0 ""
  ${EndIf}
!macroend

; The same as in installer.nsh. Never with /T: the shell that updates itself is
; the parent of this installer. Nothing may be left running for the uninstaller
; of an older Electron version, which still uses /T.
!macro closeHiChat
  Push $0
  Push $1
  StrCpy $1 0
  ${Do}
    nsExec::Exec 'taskkill /F /IM "HiChat.exe"'
    Pop $0
    ${If} $0 != 0
      ${ExitDo}
    ${EndIf}
    IntOp $1 $1 + 1
    Sleep 500
  ${LoopUntil} $1 >= 10
  nsExec::Exec 'taskkill /F /IM "audio-capture.exe"'
  Pop $0
  nsExec::Exec 'taskkill /F /IM "game-window.exe"'
  Pop $0
  Pop $1
  Pop $0
!macroend

!macro customInit
  !insertmacro findWebView2
  ${If} $0 == ""
    InitPluginsDir
    File "/oname=$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" "$%WEBVIEW2_BOOTSTRAPPER%"
    ; Without administrator rights it installs for this user.
    ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" /silent /install' $1
    !insertmacro findWebView2
    ${If} $0 == ""
      MessageBox MB_OK|MB_ICONSTOP "HiChat için gereken Microsoft Edge WebView2 kurulamadı. İnternet bağlantını denetleyip yeniden dene.$\r$\n$\r$\nMicrosoft Edge WebView2, which HiChat needs, could not be installed. Check your network and try again." /SD IDOK
      ; An update has ended the old version already: bring it back.
      ${If} ${isForceRun}
      ${AndIf} ${FileExists} "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
        Exec '"$INSTDIR\${APP_EXECUTABLE_FILENAME}"'
      ${EndIf}
      SetErrorLevel 3
      Quit
    ${EndIf}
  ${EndIf}

  !insertmacro closeHiChat
  Sleep 500

  Delete "$SMPROGRAMS\Electron.lnk"
  Delete "$DESKTOP\Electron.lnk"
!macroend

!macro customUnInit
  !insertmacro closeHiChat
  Sleep 500
!macroend

!macro customUnInstall
  ; The start-at-login entry the program made, but not during an update.
  ${IfNot} ${isUpdated}
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${APP_ID}.shell"
  ${EndIf}
!macroend
