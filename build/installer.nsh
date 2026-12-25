; HiChat! — NSIS installer extension
; -------------------------------------------------------------------------
; Restores the silent "kill running app before install" behavior that
; electron-builder shipped by default before v26. Without this macro, an
; install or update that runs while HiChat! is open shows a blocking
; "HiChat! is running. Click OK to close it." dialog — bad UX for the
; auto-updater flow, where the whole point is to install in the background
; and relaunch immediately.
;
; Hooked via package.json `build.nsis.include` = "build/installer.nsh".
; -------------------------------------------------------------------------

; Close HiChat.exe and its native helpers without /T. Auto-update spawns this
; installer FROM HiChat.exe, so while the app is still shutting down the
; installer is in its process tree: /T would kill the installer itself, leaving
; the old version in place and offering the same update again forever.
;
; /IM already matches every HiChat.exe process. Helpers are named explicitly.
; Repeat until taskkill reports nothing left (128), so no HiChat.exe remains for
; the previous version's uninstaller, whose own kill still uses /T.
; nsExec::Exec (capital E) runs the command without opening a console window.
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
  !insertmacro closeHiChat

  ; Brief pause so Windows actually releases the file handles before
  ; NSIS tries to overwrite them. 500ms is empirically enough for
  ; SetEndOfFile / CloseHandle to complete on a typical machine.
  Sleep 500

  ; Remove legacy "Electron.lnk" shortcuts left behind by builds whose
  ; productName was still the electron-builder default ("Electron"). The
  ; current installer creates "HiChat!.lnk" from productName, but NSIS
  ; uninstallers only track shortcuts they themselves created — orphans
  ; from a prior productName persist, and Windows Search picks "Electron"
  ; as the top hit on an "electron" query because the .lnk filename is
  ; what the Start Menu shows. Delete is a no-op when the file is absent.
  Delete "$SMPROGRAMS\Electron.lnk"
  Delete "$DESKTOP\Electron.lnk"
!macroend

!macro customUnInit
  ; Mirror the install-side kill on uninstall — the user is uninstalling
  ; because they want it gone, no point showing them a running-app dialog.
  !insertmacro closeHiChat
  Sleep 500
!macroend
