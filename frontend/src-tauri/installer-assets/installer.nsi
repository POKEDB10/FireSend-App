; FireSend's own setup window; Tauri fills in the names in double braces. One page with one button; where FireSend is
; installed already, one with three choices: update or repair, reinstall, uninstall.
; Kept from Tauri's template: /S /P /R /ARGS /UPDATE /NS (the updater uses them); ours: /ALL (uninstaller: also the user's
; data, without asking), /CLI= (uninstaller: the firesend.exe that knows how to forget passwords), the WebView2 step, the registry entries.
; Folders are cleaned up by installer-hooks.nsh only.
Unicode true
ManifestDPIAware true
ManifestDPIAwareness PerMonitorV2
ManifestSupportedOS all
SetCompressor /SOLID "{{compression}}"

!include LogicLib.nsh
!include WinMessages.nsh
!include nsDialogs.nsh
!include FileFunc.nsh
!include x64.nsh
!include "utils.nsh"
!include "Win\COM.nsh"
!include "Win\Propkey.nsh"
!include "{{installer_hooks}}"

!define WEBVIEW2APPGUID "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define INSTALLMODE "currentUser"
!define ARCH "{{arch}}"
!define EXE "{{main_binary_name}}.exe"
!define BUNDLEID "{{bundle_id}}"
!if "${BUNDLEID}" == ""
  !error "Folders are deleted by this name"
!endif
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUKEY "Software\\{{manufacturer}}"
!define MANUPRODUCTKEY "${MANUKEY}\${PRODUCTNAME}"

; The app's default theme (theme/themeEngine.js, default-dark). The _REF form is for Windows calls: 0xBBGGRR.
!define BG 1A1A1A
!define BG_REF 0x1A1A1A
!define INK F1F1F1
!define MUTED B0B0B0
!define ACCENT FE640B
!define ACCENT_REF 0x0B64FE
!define ACCENT_HOT_REF 0x3C85FF
!define CARD_REF 0x2B2B2B
!define CARD_HOT_REF 0x3A3A3A
!define INK_REF 0xF1F1F1
!define MUTED_REF 0xB0B0B0
!define TRACK_REF 0x353535
!define BOX_REF 0x595959

!define IN_USE "Another program is using FireSend's files, for example an AI assistant that is connected to it, or a virus scanner.$\r$\n$\r$\nClose it and try again. Nothing was changed."
Var PassiveMode
Var UpdateMode
Var NoShortcutMode
Var Dpi
Var Page        ; the dialog inside the window
Var Primary     ; the orange button
Var TitleFont
Var TextFont
Var ButtonFont
Var MarkFont
Var Hot         ; the button under the mouse or, without one, the one with the focus
Var Mouse       ; where it was, and which button had the focus, a moment ago
Var Focus
Var PrimaryText
Var Detail      ; the second line on a button
Var UpdateWords
Var VersionText
Var StepNow
Var StepLast
Var Box         ; the check box of the page
Var BoxState    ; setup: desktop shortcut
Var DeleteAppDataCheckboxState
Var FolderText
Var Note
Var Installed   ; 1: FireSend is on this PC, in $INSTDIR
Var OldVersion
Var Action      ; install, update, repair or reinstall
Var Fresh       ; reinstall: without the old servers and settings
Var Card1
Var Card2
Var Card3
Var Cli
Var PasswordsLeft
Var Keep        ; uninstaller, for a reinstall: only the old servers and settings go
Var Other       ; uninstaller: another copy of FireSend is the installed one

Name "${PRODUCTNAME}"
Caption "${PRODUCTNAME}"
UninstallCaption "${PRODUCTNAME}"
BrandingText " "
; No ": Installing" and ": Completed" in the title.
SubCaption 3 " "
SubCaption 4 " "
UninstallSubCaption 1 " "
UninstallSubCaption 2 " "
OutFile "{{out_file}}"
InstallDir "placeholder\${PRODUCTNAME}"
RequestExecutionLevel user
Icon "{{installer_icon}}"
UninstallIcon "{{installer_icon}}"
ShowInstDetails nevershow
ShowUninstDetails nevershow
AutoCloseWindow true
InstProgressFlags smooth
XPStyle on

VIProductVersion "{{version_with_build}}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "CompanyName" "{{manufacturer}}"
VIAddVersionKey "FileDescription" "${PRODUCTNAME} setup"
VIAddVersionKey "LegalCopyright" "{{copyright}}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!addplugindir "{{additional_plugins_path}}"
!if "{{uninstaller_sign_cmd}}" != ""
  !uninstfinalize '{{uninstaller_sign_cmd}}'
!endif

Page custom StartPage StartLeave
Page custom ReinstallPage ReinstallLeave
Page instfiles "" BusyPage
Page custom DonePage DoneLeave
UninstPage custom un.StartPage un.StartLeave
UninstPage instfiles "" un.BusyPage
UninstPage custom un.DonePage

LoadLanguageFile "${NSISDIR}\Contrib\Language files\English.nlf"

; ---- Drawing -------------------------------------------------------------------------------------------------------

; Sizes below are for 96 dpi.
!macro Px out value
  IntOp ${out} ${value} * $Dpi
  IntOp ${out} ${out} / 96
!macroend

; A control of a Windows class on the page; its handle is left in $0.
!macro Control class style text x y w h
  !insertmacro Px $1 ${x}
  !insertmacro Px $2 ${y}
  !insertmacro Px $3 ${w}
  !insertmacro Px $4 ${h}
  System::Call 'user32::CreateWindowExW(i 0, w "${class}", w "${text}", i ${style}|0x50000000, i r1, i r2, i r3, i r4, p $Page, p 0, p 0, p 0)p.r0'
!macroend

; The same for one that can be clicked: nsDialogs reports clicks only for controls it has made.
!macro ClickControl class style text x y w h
  !insertmacro Px $1 ${x}
  !insertmacro Px $2 ${y}
  !insertmacro Px $3 ${w}
  !insertmacro Px $4 ${h}
  nsDialogs::CreateControl "${class}" ${style}|0x50000000 0 $1 $2 $3 $4 "${text}"
  Pop $0
!macroend

; Centred; 0x80: & is a letter.
!macro Text text x y w h font color
  !insertmacro Control "STATIC" 0x81 "${text}" ${x} ${y} ${w} ${h}
  SetCtlColors $0 ${color} ${BG}
  SendMessage $0 ${WM_SETFONT} ${font} 1
!macroend

!macro DarkTheme handle
  System::Call 'uxtheme::#133(p ${handle}, i 1)'
  System::Call 'uxtheme::SetWindowTheme(p ${handle}, w "DarkMode_Explorer", p 0)'
!macroend

; Sharp at every scale: the program's own icon holds these sizes.
!macro LogoAt y
  IntOp $5 ${y} + 16
  !insertmacro Control "STATIC" 0x43 "" 236 $5 88 88
  SetCtlColors $0 "" ${BG}
  System::Call 'kernel32::GetModuleHandleW(p 0)p.r1'
  System::Call 'user32::LoadImageW(p r1, p 103, i 1, i r3, i r4, i 0)p.r2'
  SendMessage $0 0x0170 $2 0
!macroend

; The logo with moving flames, played by Windows' own animation control. Still where the user has switched animations off.
!macro Flame y
  System::Call 'user32::SystemParametersInfoW(i 0x1042, i 0, *i 1 r1, i 0)'
  ${If} $1 = 0
    !insertmacro LogoAt ${y}
  ${Else}
    StrCpy $5 100
    ${If} $Dpi >= 192
      StrCpy $5 200
    ${ElseIf} $Dpi >= 168
      StrCpy $5 175
    ${ElseIf} $Dpi >= 144
      StrCpy $5 150
    ${ElseIf} $Dpi >= 120
      StrCpy $5 125
    ${EndIf}
    System::Call '*(i 8, i 0x80)p.r1'
    System::Call 'comctl32::InitCommonControlsEx(p r1)'
    System::Free $1
    IntOp $3 $5 * 120
    IntOp $3 $3 / 100
    !insertmacro Px $1 560
    IntOp $1 $1 - $3
    IntOp $1 $1 / 2
    !insertmacro Px $2 ${y}
    System::Call 'user32::CreateWindowExW(i 0, w "SysAnimate32", w "", i 0x50000004, i r1, i r2, i r3, i r3, p $Page, p 0, p 0, p 0)p.r0'
    System::Call 'user32::SendMessageW(p r0, i 0x467, p 0, w "$PLUGINSDIR\flame-$5.avi")'
  ${EndIf}
!macroend

; A box with its words next to it. The words are a control of their own, because Windows draws a box's words black.
!macro CheckBox un text x y w checked
  !insertmacro ClickControl "BUTTON" 0x00011083 "${text}" ${x} ${y} 20 20
  StrCpy $Box $0
  SendMessage $Box ${BM_SETCHECK} ${checked} 0
  ${NSD_OnClick} $Box ${un}PaintBox
  Push $Box
  Call ${un}PaintBox
  IntOp $5 ${x} + 30
  !insertmacro ClickControl "STATIC" 0x180 "${text}" $5 ${y} ${w} 20
  SetCtlColors $0 ${INK} ${BG}
  SendMessage $0 ${WM_SETFONT} $TextFont 1
  GetFunctionAddress $1 ${un}BoxText
  nsDialogs::OnClick $0 $1
!macroend

!macro HideAll window
  FindWindow $0 "" "" ${window}
  ${While} $0 P<> 0
    ShowWindow $0 0
    FindWindow $0 "" "" ${window} $0
  ${EndWhile}
!macroend

; Windows' own X, which NSIS switches off once the files are written.
!macro AllowClose
  GetDlgItem $0 $HWNDPARENT 2
  EnableWindow $0 1
  System::Call 'user32::GetSystemMenu(p $HWNDPARENT, i 0)p.r1'
  System::Call 'user32::EnableMenuItem(p r1, i 0xF060, i 0)'
!macroend

; What a step is about, and its mark: a dot, an arrow while it runs, a tick when it is done.
!macro Step number text
  IntOp $5 ${number} * 26
  IntOp $5 $5 + 172
  IntOp $6 3000 + ${number}
  IntOp $7 $5 + 4 ; the marks sit higher in their font than letters
  !insertmacro Control "STATIC" 0x81 "" 150 $7 20 20
  System::Call 'user32::SetWindowLongW(p r0, i -12, i r6)'
  SetCtlColors $0 ${MUTED} ${BG}
  SendMessage $0 ${WM_SETFONT} $MarkFont 1
  IntOp $6 $6 + 100
  !insertmacro Control "STATIC" 0x80 "${text}" 180 $5 340 20
  System::Call 'user32::SetWindowLongW(p r0, i -12, i r6)'
  SetCtlColors $0 ${MUTED} ${BG}
  SendMessage $0 ${WM_SETFONT} $TextFont 1
  StrCpy $StepLast ${number}
!macroend

!macro StepLook color mark
  IntOp $0 3000 + $StepNow
  GetDlgItem $0 $Page $0
  SetCtlColors $0 ${ACCENT} ${BG}
  SendMessage $0 ${WM_SETTEXT} 0 "STR:${mark}"
  IntOp $0 3100 + $StepNow
  GetDlgItem $0 $Page $0
  SetCtlColors $0 ${color} ${BG}
  System::Call 'user32::InvalidateRect(p r0, p 0, i 1)'
!macroend

; A file edited in another program whose upload failed is kept in a folder "edit-...": the only copy of that work.
!macro FindEdits cache
  FindFirst $1 $2 "${cache}\edit-*"
  ${DoWhile} $2 != ""
    FindFirst $3 $4 "${cache}\$2\*.*"
    ${DoWhile} $4 != ""
      ${If} $4 != "."
      ${AndIf} $4 != ".."
        IntOp $R2 $R2 + 1
        ${If} $R2 <= 3
          StrCpy $R1 "$R1$\r$\n${cache}\$2\$4"
        ${ElseIf} $R2 = 4
          StrCpy $R1 "$R1$\r$\n..."
        ${EndIf}
      ${EndIf}
      FindNext $3 $4
    ${Loop}
    FindClose $3
    FindNext $1 $2
  ${Loop}
  FindClose $1
!macroend

; NSIS sizes letters for the whole screen; $R9 is what that has, $Dpi what the window gets.
!macro Font handle name size weight
  IntOp $4 ${size} * $Dpi
  IntOp $4 $4 / $R9
  CreateFont ${handle} "${name}" $4 ${weight}
!macroend

; $0 = 1: the folder is a link or has one somewhere in it. NSIS deletes through links, so such a folder stays.
!macro HasLink un folder
  Push "${folder}"
  Call ${un}HasLink
  Pop $0
!macroend

!macro Drawing un
Function ${un}HasLink
  Exch $0
  Push $1
  Push $2
  Push $3
  System::Call 'kernel32::GetFileAttributesW(w r0)i.r3'
  ${If} $3 = -1
    StrCpy $3 0
  ${Else}
    IntOp $3 $3 & 0x400
  ${EndIf}
  ${If} $3 <> 0
    StrCpy $3 1
  ${Else}
    FindFirst $1 $2 "$0\*.*"
    ${DoWhile} $2 != ""
      ${If} $2 != "."
      ${AndIf} $2 != ".."
      ${AndIf} ${FileExists} "$0\$2\*.*"
        Push $0
        Push "$0\$2"
        Call ${un}HasLink
        Pop $3
        Pop $0
      ${EndIf}
      ${If} $3 = 1
        ${Break}
      ${EndIf}
      FindNext $1 $2
    ${Loop}
    FindClose $1
  ${EndIf}
  StrCpy $0 $3
  Pop $3
  Pop $2
  Pop $1
  Exch $0
FunctionEnd

Function ${un}BoxText
  Pop $0
  SendMessage $Box ${BM_CLICK} 0 0
FunctionEnd

; The step that ran is done and the next one begins. Each one stays long enough to be read.
Function ${un}NextStep
  ${If} ${Silent}
    Return
  ${EndIf}
  Push $0
  ${If} $StepNow > 0
    ${If} $PassiveMode <> 1
      Sleep 200
    ${EndIf}
    !insertmacro StepLook ${INK} "${U+E73E}"
  ${EndIf}
  IntOp $StepNow $StepNow + 1
  ${If} $StepNow <= $StepLast
    !insertmacro StepLook ${INK} "${U+E76C}"
  ${ElseIf} $PassiveMode <> 1
    Sleep 350 ; the last tick
  ${EndIf}
  Pop $0
FunctionEnd

; Dark window of the right size, with only the button of ours.
Function ${un}GuiInit
  InitPluginsDir
  SetOutPath $PLUGINSDIR
  File "${ASSETS}\flame-*.avi"
  SetOutPath $TEMP
  System::Call 'user32::GetDpiForWindow(p $HWNDPARENT)i.s'
  Pop $Dpi
  ${If} $Dpi < 96 ; before Windows 10 1607
    System::Call 'user32::GetDC(p 0)p.r1'
    System::Call 'gdi32::GetDeviceCaps(p r1, i 88)i.s'
    Pop $Dpi
    System::Call 'user32::ReleaseDC(p 0, p r1)'
  ${EndIf}
  ; A low screen with everything at 200 %: the window has to fit above the taskbar.
  StrCpy $R9 $Dpi
  System::Call '*(i, i, i, i)p.r5'
  System::Call 'user32::SystemParametersInfoW(i 48, i 0, p r5, i 0)'
  System::Call '*$5(i, i.r4, i, i.r9)'
  System::Free $5
  IntOp $9 $9 - $4
  IntOp $4 $Dpi * 40
  IntOp $4 $4 / 96 ; title bar
  IntOp $9 $9 - $4
  IntOp $9 $9 * 96
  IntOp $9 $9 / 392
  ${If} $9 < $Dpi
    StrCpy $Dpi $9
  ${EndIf}
  System::Call 'uxtheme::#135(i 2)'
  !insertmacro DarkTheme $HWNDPARENT
  System::Call 'dwmapi::DwmSetWindowAttribute(p $HWNDPARENT, i 20, *i 1, i 4)'
  System::Call 'dwmapi::DwmSetWindowAttribute(p $HWNDPARENT, i 35, *i ${BG_REF}, i 4)'
  SetCtlColors $HWNDPARENT ${INK} ${BG}

  !insertmacro Font $TitleFont "Segoe UI Semibold" 20 600
  !insertmacro Font $TextFont "Segoe UI" 10 400
  !insertmacro Font $ButtonFont "Segoe UI Semibold" 11 600
  !insertmacro Font $MarkFont "Segoe MDL2 Assets" 9 400

  ; Everything of the old wizard goes, except the place for the pages and the button.
  !insertmacro HideAll $HWNDPARENT

  !insertmacro Px $1 560
  !insertmacro Px $2 392
  System::Call '*(i, i, i, i)p.r5'
  System::Call 'user32::GetWindowRect(p $HWNDPARENT, p r5)'
  System::Call '*$5(i.r6, i.r7, i.r8, i.r9)'
  IntOp $6 $8 - $6
  IntOp $7 $9 - $7
  System::Call 'user32::GetClientRect(p $HWNDPARENT, p r5)'
  System::Call '*$5(i, i, i.r8, i.r9)'
  IntOp $6 $6 - $8
  IntOp $7 $7 - $9
  IntOp $6 $6 + $1
  IntOp $7 $7 + $2
  System::Call 'user32::SystemParametersInfoW(i 48, i 0, p r5, i 0)'
  System::Call '*$5(i.r3, i.r4, i.r8, i.r9)'
  System::Free $5
  IntOp $8 $8 + $3
  IntOp $8 $8 - $6
  IntOp $8 $8 / 2
  IntOp $9 $9 + $4
  IntOp $9 $9 - $7
  IntOp $9 $9 / 2
  System::Call 'user32::SetWindowPos(p $HWNDPARENT, p 0, i r8, i r9, i r6, i r7, i 0x14)'

  !insertmacro Px $2 312
  GetDlgItem $0 $HWNDPARENT 1018
  System::Call 'user32::SetWindowPos(p r0, p 0, i 0, i 0, i r1, i r2, i 0x14)'
  GetDlgItem $Primary $HWNDPARENT 1
FunctionEnd

; The dialog gives the first control on the page the focus; Enter should press the orange button.
Function ${un}FocusPrimary
  ${NSD_KillTimer} ${un}FocusPrimary
  SendMessage $HWNDPARENT 0x0028 $Primary 1
FunctionEnd

; Windows has no coloured buttons, so a button shows a picture painted here: a rounded area with a text on it. It stays a
; real button for the keyboard and for screen readers. Painted four times as big and scaled down for smooth corners.
; $0 button, $R5 colour, $R6 corners, $R7 font, $R8 text, $R9 text colour, $Detail second line.
Function ${un}Paint
  System::Call '*(i, i, i, i)p.r9'
  System::Call 'user32::GetClientRect(p r0, p r9)'
  System::Call '*$9(i, i, i.r3, i.r4)'
  IntOp $1 $3 * 4
  IntOp $2 $4 * 4
  System::Call 'user32::GetDC(p r0)p.r5'
  System::Call 'gdi32::CreateCompatibleDC(p r5)p.R1'
  System::Call 'gdi32::CreateCompatibleBitmap(p r5, i r1, i r2)p.R2'
  System::Call 'gdi32::SelectObject(p R1, p R2)p.R3'
  System::Call '*$9(i 0, i 0, i r1, i r2)'
  System::Call 'gdi32::CreateSolidBrush(i ${BG_REF})p.r8'
  System::Call 'user32::FillRect(p R1, p r9, p r8)'
  System::Call 'gdi32::DeleteObject(p r8)'
  System::Call 'gdi32::CreateSolidBrush(i R5)p.r8'
  System::Call 'gdi32::SelectObject(p R1, p r8)p.R4'
  System::Call 'gdi32::GetStockObject(i 8)p.r6' ; no outline
  System::Call 'gdi32::SelectObject(p R1, p r6)'
  IntOp $6 $R6 * 8
  !insertmacro Px $6 $6
  IntOp $1 $1 + 1
  IntOp $2 $2 + 1
  System::Call 'gdi32::RoundRect(p R1, i 0, i 0, i r1, i r2, i r6, i r6)'
  IntOp $1 $1 - 1
  IntOp $2 $2 - 1
  System::Call 'gdi32::SelectObject(p R1, p R4)'
  System::Call 'gdi32::DeleteObject(p r8)'
  System::Call 'gdi32::CreateCompatibleDC(p r5)p.r6'
  System::Call 'gdi32::CreateCompatibleBitmap(p r5, i r3, i r4)p.r7'
  System::Call 'gdi32::SelectObject(p r6, p r7)p.r8'
  System::Call 'gdi32::SetStretchBltMode(p r6, i 4)'
  System::Call 'gdi32::SetBrushOrgEx(p r6, i 0, i 0, p 0)'
  System::Call 'gdi32::StretchBlt(p r6, i 0, i 0, i r3, i r4, p R1, i 0, i 0, i r1, i r2, i 0xCC0020)'
  System::Call 'gdi32::SelectObject(p R1, p R3)'
  System::Call 'gdi32::DeleteObject(p R2)'
  System::Call 'gdi32::DeleteDC(p R1)'
  System::Call 'gdi32::SelectObject(p r6, p R7)p.R4'
  System::Call 'gdi32::SetBkMode(p r6, i 1)'
  System::Call 'gdi32::SetTextColor(p r6, i R9)'
  ${If} $Detail == ""
    System::Call '*$9(i 0, i 0, i r3, i r4)'
    System::Call 'user32::DrawTextW(p r6, w R8, i -1, p r9, i 0x25)'
  ${Else}
    IntOp $1 $4 / 2
    IntOp $1 $1 + 2
    !insertmacro Px $2 18
    IntOp $3 $3 - $2
    !insertmacro Px $4 6
    System::Call '*$9(i r2, i r4, i r3, i r1)'
    System::Call 'user32::DrawTextW(p r6, w R8, i -1, p r9, i 0x8824)'
    System::Call 'gdi32::SelectObject(p r6, p $TextFont)'
    ${If} $R9 = ${INK_REF}
      System::Call 'gdi32::SetTextColor(p r6, i ${MUTED_REF})'
    ${EndIf}
    IntOp $4 $1 * 2
    System::Call '*$9(i r2, i r1, i r3, i r4)'
    System::Call 'user32::DrawTextW(p r6, w "$Detail", i -1, p r9, i 0x8820)'
  ${EndIf}
  System::Free $9
  System::Call 'gdi32::SelectObject(p r6, p R4)'
  System::Call 'gdi32::SelectObject(p r6, p r8)'
  System::Call 'gdi32::DeleteDC(p r6)'
  System::Call 'user32::ReleaseDC(p r0, p r5)'
  SendMessage $0 0x00F7 0 $7 $6
  System::Call 'gdi32::DeleteObject(p r6)' ; the picture before
FunctionEnd

Function ${un}PaintPrimary
  StrCpy $0 $Primary
  StrCpy $R5 ${ACCENT_REF}
  ${If} $Hot P= $Primary
    StrCpy $R5 ${ACCENT_HOT_REF}
  ${EndIf}
  StrCpy $R6 8
  StrCpy $R7 $ButtonFont
  StrCpy $R8 $PrimaryText
  StrCpy $R9 ${BG_REF}
  StrCpy $Detail ""
  Call ${un}Paint
FunctionEnd

; A timer: the button under the mouse gets lighter, or the one with the focus, whichever has changed last.
Function ${un}Hover
  System::Store "S"
  System::Call '*(i, i)p.r1'
  System::Call 'user32::GetCursorPos(p r1)'
  System::Call '*$1(l.r2)'
  System::Free $1
  System::Call 'user32::WindowFromPoint(l r2)p.r3'
  System::Call 'user32::GetFocus()p.r4'
  ${If} $2 == $Mouse
  ${AndIf} $4 P= $Focus
    System::Store "L"
    Return
  ${EndIf}
  ${If} $4 P<> $Focus
    StrCpy $3 $4
  ${ElseIf} $3 P<> $Primary
  !if "${un}" == ""
  ${AndIf} $3 P<> $Card1
  ${AndIf} $3 P<> $Card2
  ${AndIf} $3 P<> $Card3
  !endif
    StrCpy $3 $4
  ${EndIf}
  StrCpy $Mouse $2
  StrCpy $Focus $4
  ${If} $3 P<> $Hot
    StrCpy $Hot $3
    Call ${un}PaintButtons
  ${EndIf}
  System::Store "L"
FunctionEnd

; The one orange button, with the text on the stack.
Function ${un}ShowPrimary
  Pop $PrimaryText
  StrCpy $R8 $PrimaryText
  SendMessage $Primary ${WM_SETTEXT} 0 "STR:$R8"
  !insertmacro Px $1 170
  !insertmacro Px $2 318
  !insertmacro Px $3 220
  !insertmacro Px $4 44
  System::Call 'user32::SetWindowPos(p $Primary, p 0, i r1, i r2, i r3, i r4, i 0x10)'
  ${NSD_AddStyle} $Primary 0x80
  Call ${un}PaintPrimary
  GetDlgItem $0 $HWNDPARENT 3 ; Back, shown again by NSIS
  ShowWindow $0 0
  EnableWindow $Primary 1
  ShowWindow $Primary 5
  ${NSD_CreateTimer} ${un}FocusPrimary 10
  ${NSD_CreateTimer} ${un}Hover 60
FunctionEnd

Function ${un}PaintBox
  Pop $0
  SendMessage $Box ${BM_GETCHECK} 0 0 $0
  ${If} $0 = 1
    StrCpy $R5 ${ACCENT_REF}
    StrCpy $R8 "${U+E73E}"
  ${Else}
    StrCpy $R5 ${BOX_REF}
    StrCpy $R8 ""
  ${EndIf}
  StrCpy $0 $Box
  StrCpy $R6 4
  StrCpy $R7 $MarkFont
  StrCpy $R9 ${BG_REF}
  StrCpy $Detail ""
  Call ${un}Paint
FunctionEnd

; Moving logo, heading ($R8) and a thin orange line that fills; the steps come between them.
Function ${un}Busy
  ShowWindow $Primary 0
  GetDlgItem $0 $HWNDPARENT 3
  ShowWindow $0 0
  FindWindow $Page "#32770" "" $HWNDPARENT
  !insertmacro Px $3 560
  !insertmacro Px $4 392
  System::Call 'user32::SetWindowPos(p $Page, p 0, i 0, i 0, i r3, i r4, i 0x14)'
  SetCtlColors $Page ${INK} ${BG}
  !insertmacro HideAll $Page
  StrCpy $StepNow 0
  !insertmacro Flame 14
  !insertmacro Text "$R8" 20 138 520 38 $TitleFont ${INK}
  GetDlgItem $0 $Page 1004
  System::Call 'uxtheme::SetWindowTheme(p r0, w " ", w " ")'
  ${NSD_RemoveExStyle} $0 0x20200
  ${NSD_RemoveStyle} $0 0x00800000
  SendMessage $0 0x0409 0 ${ACCENT_REF}
  SendMessage $0 0x2001 0 ${TRACK_REF}
  ; Almost everything is in one file, so a bar that fills would stand still: this one runs.
  ${NSD_AddStyle} $0 0x08
  SendMessage $0 0x040A 1 25
  !insertmacro Px $1 110
  !insertmacro Px $2 336
  !insertmacro Px $3 340
  !insertmacro Px $4 6
  System::Call 'user32::SetWindowPos(p r0, p 0, i r1, i r2, i r3, i r4, i 0x74)'
FunctionEnd

; Ends the programs that run from $INSTDIR, and only those: a portable copy elsewhere stays open.
; Asks first when somebody is there to answer. Without anybody it never ends one that holds unsaved text (the app says
; so with an event of its own, `file_windows.rs`) or cannot say it (up to 0.3.1). $R0 = 1: may go on.
Function ${un}CloseRunning
  StrCpy $R0 1
  System::Call 'rstrtmgr::RmStartSession(*i.r1, i 0, w .r2)i.r0'
  ${If} $0 <> 0
    Return
  ${EndIf}
  System::Call '*(w "$INSTDIR\${EXE}", w "$INSTDIR\firesend.exe", w "$INSTDIR\FireSend Desktop.exe")p.r3'
  System::Call 'rstrtmgr::RmRegisterResources(i r1, i 3, p r3, i 0, p 0, i 0, p 0)i.r0'
  System::Free $3
  System::Alloc 21376 ; room for 32 programs of 668 bytes
  Pop $4
  System::Call 'rstrtmgr::RmGetList(i r1, *i.r5, *i 32 r6, p r4, *i.r7)i.r0'
  ${If} $0 = 0
  ${AndIf} $6 > 0
    IntOp $6 $6 - 1
    ; First look, then ask, then end them.
    StrCpy $R4 0
    ${Do}
    StrCpy $R1 0
    StrCpy $R2 0
    StrCpy $R3 0
    ${For} $7 0 $6
      Call ${un}OpenRunning
      ${If} $9 P<> 0
        StrCpy $2 $5
        StrCpy $3 1
        ${If} $UpdateMode = 1
        ${AndIf} $2 != "$INSTDIR\firesend.exe" ; it has started the setup and is about to end by itself
          System::Call 'kernel32::WaitForSingleObject(p r9, i 10000)i.r3'
        ${EndIf}
        ${If} $3 <> 0
          StrCpy $R1 1
          System::Call 'kernel32::OpenEventW(i 0x100000, i 0, w "Local\FireSendUnsaved-$8")p.r5'
          ${If} $5 P<> 0
            System::Call 'kernel32::WaitForSingleObject(p r5, i 0)i.r0'
            ${If} $0 = 0
              StrCpy $R2 1
            ${EndIf}
            System::Call 'kernel32::CloseHandle(p r5)'
          ${ElseIf} $2 != "$INSTDIR\firesend.exe" ; that one has no editor
            StrCpy $R3 1
          ${EndIf}
        ${EndIf}
        System::Call 'kernel32::CloseHandle(p r9)'
      ${EndIf}
    ${Next}
    ${If} $R1 = 1
      ${If} ${Silent}
      ${OrIf} $PassiveMode = 1
        ${If} $R2 = 1
        ${OrIf} $R3 = 1
          StrCpy $R0 0
        ${EndIf}
      ${ElseIf} $R2 = 1
        ${If} ${Cmd} `MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "FireSend is open and its editor has text you have not saved.$\r$\n$\r$\nPress Cancel to save it first. OK closes FireSend and the text is lost." IDCANCEL`
          StrCpy $R0 0
        ${EndIf}
      ${ElseIf} $R4 = 0
        ${If} ${Cmd} `MessageBox MB_OKCANCEL|MB_ICONQUESTION "FireSend is open. Close it now?$\r$\n$\r$\nTransfers that are running stop; they can go on the next time you open FireSend." IDCANCEL`
          StrCpy $R0 0
        ${Else}
          StrCpy $R4 1 ; look again: something can have been typed while the question was there
          ${Continue}
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ${Break}
    ${Loop}
    ${If} $R0 = 1
      ${For} $7 0 $6
        Call ${un}OpenRunning
        ${If} $9 P<> 0
          System::Call 'kernel32::TerminateProcess(p r9, i 0)'
          System::Call 'kernel32::WaitForSingleObject(p r9, i 5000)'
          System::Call 'kernel32::CloseHandle(p r9)'
        ${EndIf}
      ${Next}
    ${EndIf}
  ${EndIf}
  System::Free $4
  System::Call 'rstrtmgr::RmEndSession(i r1)'
FunctionEnd

; Program number $7 of the list in $4: its handle in $9 (0: not one of ours) and its number in $8. Windows also lists
; programs that only have the file open, a virus scanner for example.
Function ${un}OpenRunning
  IntOp $8 $7 * 668
  IntOp $8 $4 + $8
  System::Call '*$8(i.r8)'
  System::Call 'kernel32::OpenProcess(i 0x101001, i 0, i r8)p.r9'
  ${If} $9 P<> 0
    System::Call 'kernel32::QueryFullProcessImageNameW(p r9, i 0, w .r5, *i ${NSIS_MAX_STRLEN})'
    ${If} $5 != "$INSTDIR\${EXE}"
    ${AndIf} $5 != "$INSTDIR\firesend.exe"
    ${AndIf} $5 != "$INSTDIR\FireSend Desktop.exe"
      System::Call 'kernel32::CloseHandle(p r9)'
      StrCpy $9 0
    ${EndIf}
  ${EndIf}
FunctionEnd

; $R0 = 1: the program files can be replaced or deleted. Asked before anything is changed.
Function ${un}CheckFree
  StrCpy $R0 1
  Push "$INSTDIR\firesend.exe"
  Push "$INSTDIR\${EXE}"
  ${For} $1 1 2
    Pop $0
    ${If} ${FileExists} "$0"
      SetFileAttributes "$0" NORMAL
      ${For} $3 1 10 ; a virus scanner may have it for a moment
        ClearErrors
        FileOpen $2 "$0" a
        ${IfNot} ${Errors}
          FileClose $2
          ${Break}
        ${EndIf}
        Sleep 300
      ${Next}
      ${If} $3 > 10
        StrCpy $R0 0
      ${EndIf}
    ${EndIf}
  ${Next}
  ClearErrors
FunctionEnd

; Before the user's data goes. $R0 = 1: may go on.
Function ${un}AskAboutEdits
  StrCpy $R0 1
  StrCpy $R1 ""
  StrCpy $R2 0
  !insertmacro FindEdits "$APPDATA\${BUNDLEID}\viewer_cache"
  !insertmacro FindEdits "$LOCALAPPDATA\FireSendDesktop\viewer_cache"
  !insertmacro FindEdits "$INSTDIR\data\viewer_cache"
  ${If} $R1 != ""
  ${AndIf} ${Cmd} `MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "Edited files with changes that never reached the server: $R2$\r$\n$R1$\r$\n$\r$\nThey are deleted with the settings. To keep them, press Cancel and copy them, or clear the box." IDCANCEL`
    StrCpy $R0 0
  ${EndIf}
FunctionEnd

Function ${un}ReadArguments
  !insertmacro SetContext
  ${GetOptions} $CMDLINE "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}
  ${GetOptions} $CMDLINE "/NS" $NoShortcutMode
  ${IfNot} ${Errors}
    StrCpy $NoShortcutMode 1
  ${EndIf}
  ${GetOptions} $CMDLINE "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}
  ; It deletes the user's data: only as a word of its own, not as /ALLUSERS or a part of a path.
  StrCpy $Fresh 0
  StrCpy $0 " $CMDLINE "
  StrCpy $1 0
  ${Do}
    StrCpy $2 $0 6 $1
    ${If} $2 == " /ALL "
      StrCpy $Fresh 1
    ${EndIf}
    IntOp $1 $1 + 1
  ${LoopUntil} $2 == ""
  ${GetOptions} $CMDLINE "/CLI=" $Cli
FunctionEnd
!macroend

!insertmacro Drawing ""
!insertmacro Drawing "un."

; ---- Setup ---------------------------------------------------------------------------------------------------------

; $0 = 1: folder $4 has a program file of FireSend. The entry alone is no proof: the folder can be another program's by now.
!macro IsOurs
  StrCpy $0 0
  ${If} $4 != ""
    ${If} ${FileExists} "$4\${EXE}"
    ${OrIf} ${FileExists} "$4\FireSend Desktop.exe" ; the name of old versions
    ${OrIf} ${FileExists} "$4\firesend.exe"
      StrCpy $0 1
    ${EndIf}
  ${EndIf}
!macroend

; An update that cannot be done brings the old version back, which has closed itself for it.
Function BringBack
  ${If} $PassiveMode = 1
  ${AndIf} ${FileExists} "$INSTDIR\${EXE}"
  ${AndIfNot} ${FileExists} "$INSTDIR\${EXE}.firesend-old" ; or it is the new one, which could not be taken back
    ${GetOptions} $CMDLINE "/R" $R0
    ${IfNot} ${Errors}
      nsis_tauri_utils::RunAsUser "$INSTDIR\${EXE}" ""
    ${EndIf}
  ${EndIf}
FunctionEnd

; The setup and the uninstaller, unless the setup has started it.
!macro OnlyOne un
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\${BUNDLEID}.setup")p.r0 ?e'
  Pop $1
  ${If} $1 = 183
    MessageBox MB_OK|MB_ICONINFORMATION "The FireSend setup or uninstaller is open already." /SD IDOK
    !if "${un}" == ""
      Call BringBack
    !endif
    SetErrorLevel 3
    Quit
  ${EndIf}
!macroend

; $0 = 1: FireSend is in folder $4.
!macro IsThere
  StrCpy $0 0
  ${If} $4 != ""
    ${If} ${FileExists} "$4\${EXE}"
    ${OrIf} ${FileExists} "$4\FireSend Desktop.exe" ; the name of old versions
      ${If} ${FileExists} "$4\uninstall.exe"
        StrCpy $0 1
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

Function .onInit
  Call ReadArguments
  ; One copy for each user: where it is, there it stays, also when /D names another folder.
  ReadRegStr $4 HKCU "${UNINSTKEY}" "InstallLocation"
  StrCpy $0 $4 1
  ${If} $0 == '"'
    StrCpy $4 $4 -1 1
  ${EndIf}
  ReadRegStr $OldVersion HKCU "${UNINSTKEY}" "DisplayVersion"
  !insertmacro IsOurs
  ${If} $0 = 1
  ${AndIf} $OldVersion != ""
    ; Also when a virus scanner or a clean-up took some of its files: that is what the repair is for.
    StrCpy $Installed 1
    StrCpy $INSTDIR $4
  ${Else}
    ${If} $INSTDIR == "placeholder\${PRODUCTNAME}"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
      ReadRegStr $4 HKCU "${MANUPRODUCTKEY}" ""
      ${If} $4 != ""
        StrCpy $INSTDIR $4
      ${EndIf}
    ${EndIf}
    StrCpy $4 $INSTDIR
    !insertmacro IsThere
    StrCpy $Installed $0
  ${EndIf}
  !insertmacro OnlyOne ""
  Call FirstChoice
  ; A shortcut the user has removed stays away.
  StrCpy $BoxState 1
  ${If} $Installed = 1
  ${AndIfNot} ${FileExists} "$DESKTOP\${PRODUCTNAME}.lnk"
    StrCpy $BoxState 0
  ${EndIf}
FunctionEnd

Function FirstChoice
  StrCpy $Action "install"
  ${If} $Installed = 1
    StrCpy $Action "repair"
    ${If} $OldVersion != "${VERSION}"
    ${AndIf} $OldVersion != ""
      StrCpy $Action "update"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function .onGUIInit
  Call GuiInit
FunctionEnd

; A choice: a wide button with a line that says what it does. Its handle goes to the variable.
!macro Card var title detail y
  !insertmacro ClickControl "BUTTON" 0x00010080 "${title}. ${detail}" 60 ${y} 440 58
  StrCpy ${var} $0
  ${NSD_OnClick} $0 CardClick
!macroend

!macro PaintCard var title detail color hot ink
  ${If} ${var} P<> 0
    StrCpy $0 ${var}
    StrCpy $R5 ${color}
    ${If} $Hot P= ${var}
      StrCpy $R5 ${hot}
    ${EndIf}
    StrCpy $R6 8
    StrCpy $R7 $ButtonFont
    StrCpy $R8 "${title}"
    StrCpy $R9 ${ink}
    StrCpy $Detail "${detail}"
    Call Paint
  ${EndIf}
!macroend

!define REPAIR_WORDS "Puts the program files back. Your settings stay."
!define REINSTALL_WORDS "Installs it from scratch, with or without your settings."
!define UNINSTALL_WORDS "Removes FireSend from this PC."

Function PaintButtons
  ${If} $Card1 P= 0
    Call PaintPrimary
    Return
  ${EndIf}
  ${If} $Action == "update"
    !insertmacro PaintCard $Card1 "$PrimaryText" "$UpdateWords" ${ACCENT_REF} ${ACCENT_HOT_REF} ${BG_REF}
  ${Else}
    !insertmacro PaintCard $Card1 "Repair" "${REPAIR_WORDS}" ${ACCENT_REF} ${ACCENT_HOT_REF} ${BG_REF}
  ${EndIf}
  !insertmacro PaintCard $Card2 "Reinstall" "${REINSTALL_WORDS}" ${CARD_REF} ${CARD_HOT_REF} ${INK_REF}
  !insertmacro PaintCard $Card3 "Uninstall" "${UNINSTALL_WORDS}" ${CARD_REF} ${CARD_HOT_REF} ${INK_REF}
FunctionEnd

; The place for the pages: with room for the orange button below it, or without.
!macro PageHeight h
  !insertmacro Px $1 560
  !insertmacro Px $2 ${h}
  GetDlgItem $0 $HWNDPARENT 1018
  System::Call 'user32::SetWindowPos(p r0, p 0, i 0, i 0, i r1, i r2, i 0x14)'
!macroend

Function StartPage
  ${If} $PassiveMode = 1
    Abort
  ${EndIf}
  StrCpy $Card1 0
  ${If} $Installed = 1
    Call InstalledPage
    Return
  ${EndIf}
  nsDialogs::Create 1018
  Pop $Page
  SetCtlColors $Page ${INK} ${BG}
  !insertmacro Flame 14
  !insertmacro Text "FireSend" 20 138 520 38 $TitleFont ${INK}
  !insertmacro Text "Version ${VERSION}" 20 176 520 20 $TextFont ${MUTED}

  !insertmacro Control "STATIC" 0x8080 "$INSTDIR" 70 220 320 20 ; too long: ... in the middle
  SetCtlColors $0 ${MUTED} ${BG}
  SendMessage $0 ${WM_SETFONT} $TextFont 1
  StrCpy $FolderText $0
  !insertmacro ClickControl "BUTTON" 0x00010000 "Change..." 400 215 90 30
  SetCtlColors $0 "" ${BG}
  !insertmacro DarkTheme $0
  SendMessage $0 ${WM_SETFONT} $TextFont 1
  ${NSD_OnClick} $0 PickFolder
  !insertmacro CheckBox "" "Shortcut on the desktop" 70 260 200 $BoxState
  Push "Install"
  Call ShowPrimary
  nsDialogs::Show
FunctionEnd

Function InstalledPage
  Call FirstChoice ; also after "Back"
  !insertmacro PageHeight 392
  nsDialogs::Create 1018
  Pop $Page
  SetCtlColors $Page ${INK} ${BG}
  !insertmacro Flame 0
  !insertmacro Text "FireSend is installed" 20 116 520 38 $TitleFont ${INK}
  ${If} $OldVersion == ""
    StrCpy $OldVersion "${VERSION}"
  ${EndIf}
  !insertmacro Text "Version $OldVersion" 20 152 520 20 $TextFont ${MUTED}
  StrCpy $VersionText $0
  ${If} $Action == "update"
    nsis_tauri_utils::SemverCompare "${VERSION}" "$OldVersion"
    Pop $0
    StrCpy $PrimaryText "Update to ${VERSION}"
    StrCpy $UpdateWords "Your servers and settings stay."
    ${If} $0 = -1
      StrCpy $PrimaryText "Go back to ${VERSION}"
      StrCpy $UpdateWords "This setup is older than the FireSend on this PC."
    ${EndIf}
    !insertmacro Card $Card1 "$PrimaryText" "$UpdateWords" 184
  ${Else}
    !insertmacro Card $Card1 "Repair" "${REPAIR_WORDS}" 184
  ${EndIf}
  !insertmacro Card $Card2 "Reinstall" "${REINSTALL_WORDS}" 250
  !insertmacro Card $Card3 "Uninstall" "${UNINSTALL_WORDS}" 316
  StrCpy $Hot 0
  Call PaintButtons
  ShowWindow $Primary 0
  GetDlgItem $0 $HWNDPARENT 3
  ShowWindow $0 0
  ${NSD_CreateTimer} Hover 60
  nsDialogs::Show
FunctionEnd

Function CardClick
  Pop $0
  ${If} $0 P= $Card3
    Call RunUninstaller
    Return
  ${EndIf}
  ${If} $0 P= $Card2
    StrCpy $Action "reinstall"
  ${EndIf}
  System::Call 'user32::PostMessageW(p $HWNDPARENT, i 0x408, p 1, p 0)'
FunctionEnd

; Uninstallers of this setup, not the one in the folder: that one can be missing, damaged or of an old version.
!macro OurUninstaller
  InitPluginsDir
  WriteUninstaller "$PLUGINSDIR\uninstall.exe"
  SetOutPath $PLUGINSDIR
  {{#each binaries}}
    File /a "/oname={{this}}" "{{no-escape @key}}"
  {{/each}}
  SetOutPath $TEMP
!macroend

!macro ShowCards how
  ShowWindow $Card1 ${how}
  ShowWindow $Card2 ${how}
  ShowWindow $Card3 ${how}
!macroend

Function RunUninstaller
  System::Call 'user32::LoadCursorW(p 0, p 32514)p.r0'
  System::Call 'user32::SetCursor(p r0)'
  ; It is at the end of the packed files, which takes a few seconds.
  !insertmacro ShowCards 0
  SendMessage $VersionText ${WM_SETTEXT} 0 "STR:Getting the uninstaller ready..."
  System::Call 'user32::UpdateWindow(p $HWNDPARENT)'
  System::Call 'user32::UpdateWindow(p $Page)'
  System::Call 'user32::UpdateWindow(p $VersionText)'
  !insertmacro OurUninstaller
  ShowWindow $HWNDPARENT 0
  ExecWait '"$PLUGINSDIR\uninstall.exe" /CLI="$PLUGINSDIR\firesend.exe" _?=$INSTDIR'
  StrCpy $4 $INSTDIR
  !insertmacro IsThere
  ReadRegStr $1 HKCU "${UNINSTKEY}" "DisplayVersion"
  ${If} $0 = 1
  ${OrIf} $1 != "" ; the user has changed their mind
    SendMessage $VersionText ${WM_SETTEXT} 0 "STR:Version $OldVersion"
    !insertmacro ShowCards 5
    ShowWindow $HWNDPARENT 5
    BringToFront
  ${Else}
    ; Like the X. The loop of nsDialogs swallows a "Quit" and the setup would stay, without a window.
    System::Call 'user32::PostMessageW(p $HWNDPARENT, i 0x10, p 0, p 0)'
  ${EndIf}
FunctionEnd

Function ReinstallPage
  ${If} $Action != "reinstall"
  ${OrIf} $PassiveMode = 1
    Abort
  ${EndIf}
  StrCpy $Card1 0
  !insertmacro PageHeight 312
  nsDialogs::Create 1018
  Pop $Page
  SetCtlColors $Page ${INK} ${BG}
  !insertmacro Flame 14
  !insertmacro Text "Reinstall FireSend?" 20 138 520 38 $TitleFont ${INK}
  !insertmacro Text "All program files are replaced. Your servers and settings stay, unless you tick the box." 20 176 520 20 $TextFont ${MUTED}
  !insertmacro CheckBox "" "Also delete my saved servers, passwords, settings and history" 70 226 420 0
  Push "Reinstall"
  Call ShowPrimary
  GetDlgItem $0 $HWNDPARENT 3
  !insertmacro Px $1 70
  !insertmacro Px $2 325
  !insertmacro Px $3 80
  !insertmacro Px $4 30
  System::Call 'user32::SetWindowPos(p r0, p 0, i r1, i r2, i r3, i r4, i 0x54)'
  SetCtlColors $0 "" ${BG}
  !insertmacro DarkTheme $0
  SendMessage $0 ${WM_SETFONT} $TextFont 1
  SendMessage $0 ${WM_SETTEXT} 0 "STR:Back"
  EnableWindow $0 1
  nsDialogs::Show
FunctionEnd

Function ReinstallLeave
  ${NSD_GetState} $Box $Fresh
  Call MayChange
  ${If} $Fresh = 1
    Call AskAboutEdits
    ${If} $R0 <> 1
      Abort
    ${EndIf}
  ${EndIf}
FunctionEnd

; Nothing is changed unless FireSend is closed, its files are free and there is room.
Function MayChange
  Call CloseRunning
  ${If} $R0 <> 1
    Abort
  ${EndIf}
  Call CheckFree
  ${If} $R0 <> 1
    MessageBox MB_OK|MB_ICONSTOP "${IN_USE}" /SD IDOK
    Abort
  ${EndIf}
  StrCpy $R0 1
FunctionEnd

Function PickFolder
  Pop $0
  nsDialogs::SelectFolderDialog "Install FireSend in" "$INSTDIR"
  Pop $0
  ${If} $0 == error
    Return
  ${EndIf}
  ; Always a folder of our own, so that nothing else gets mixed in.
  ${GetFileName} $0 $1
  ${If} $1 != "${PRODUCTNAME}"
    StrCpy $1 $0 1 -1
    ${If} $1 == "\"
      StrCpy $0 $0 -1
    ${EndIf}
    StrCpy $0 "$0\${PRODUCTNAME}"
  ${EndIf}
  StrCpy $INSTDIR $0
  ${NSD_SetText} $FolderText $INSTDIR
FunctionEnd

; $R0 = 1: the folder is ours or has no other program's uninstaller, which ours would replace.
Function CheckFolder
  StrCpy $R0 1
  StrCpy $4 $INSTDIR
  !insertmacro IsOurs
  ${If} $0 = 0
  ${AndIf} ${FileExists} "$INSTDIR\uninstall.exe"
    MessageBox MB_OK|MB_ICONSTOP "$INSTDIR holds the uninstaller of another program, or what is left of a damaged FireSend.$\r$\n$\r$\nChoose another folder, or empty this one first." /SD IDOK
    StrCpy $R0 0
  ${EndIf}
FunctionEnd

Function StartLeave
  ${If} $Installed <> 1 ; the other page has no such box
    ${NSD_GetState} $Box $BoxState
  ${EndIf}
  Call CheckFolder
  ${If} $R0 <> 1
    Abort
  ${EndIf}
  ${If} $Action != "reinstall"
    Call MayChange
  ${EndIf}
FunctionEnd

Function BusyPage
  !insertmacro PageHeight 392
  ${If} $Action == "update"
    StrCpy $R8 "Installing version ${VERSION}"
  ${ElseIf} $Action == "repair"
    StrCpy $R8 "Repairing FireSend"
  ${ElseIf} $Action == "reinstall"
    StrCpy $R8 "Reinstalling FireSend"
  ${Else}
    StrCpy $R8 "Installing FireSend"
  ${EndIf}
  Call Busy
  !insertmacro Step 1 "Getting ready"
  !insertmacro Step 2 "Copying the program files"
  !insertmacro Step 3 "Checking that they start"
  ${If} $Action == "reinstall"
    !insertmacro Step 4 "Replacing the old copy"
  ${ElseIf} $Action == "update"
    !insertmacro Step 4 "Replacing the old version"
  ${Else}
    !insertmacro Step 4 "Setting up shortcuts and links"
  ${EndIf}
FunctionEnd

Function DonePage
  ${If} $PassiveMode = 1
    Abort
  ${EndIf}
  !insertmacro PageHeight 312
  nsDialogs::Create 1018
  Pop $Page
  SetCtlColors $Page ${INK} ${BG}
  !insertmacro Flame 14
  StrCpy $R8 "FireSend is ready"
  ${If} $Action == "update"
    StrCpy $R8 "FireSend ${VERSION} is ready"
  ${ElseIf} $Action == "repair"
    StrCpy $R8 "FireSend is repaired"
  ${EndIf}
  !insertmacro Text "$R8" 20 140 520 38 $TitleFont ${INK}
  !insertmacro Text "You find it in the Start menu." 20 184 520 20 $TextFont ${MUTED}
  Push "Open FireSend"
  Call ShowPrimary
  !insertmacro AllowClose
  nsDialogs::Show
FunctionEnd

Function DoneLeave
  nsis_tauri_utils::RunAsUser "$INSTDIR\${EXE}" ""
FunctionEnd

; The new files wait next to the old ones until all are there and one has been started. Nothing is lost before that.
!macro DropNew name
  Delete "$INSTDIR\${name}.firesend-new"
!macroend

; $R0 = 0 from here on: it did not work.
!macro PutInPlace name
  Delete "$INSTDIR\${name}.firesend-old"
  ${If} ${FileExists} "$INSTDIR\${name}.firesend-old"
    StrCpy $R0 0
  ${EndIf}
  ${If} $R0 = 1
    ${If} ${FileExists} "$INSTDIR\${name}"
      Rename "$INSTDIR\${name}" "$INSTDIR\${name}.firesend-old"
    ${Else}
      FileOpen $3 "$INSTDIR\${name}.firesend-none" w ; for PutBack: there was none before
      FileClose $3
    ${EndIf}
    ${For} $3 1 10 ; a virus scanner may have the new file for a moment
      ClearErrors
      Rename "$INSTDIR\${name}.firesend-new" "$INSTDIR\${name}"
      ${IfNot} ${Errors}
        ${Break}
      ${EndIf}
      Sleep 300
    ${Next}
    ${If} $3 > 10
      StrCpy $R0 0
    ${EndIf}
  ${EndIf}
!macroend

!macro PutBack name
  ; Only what this setup has changed: a missing new file alone (a virus scanner took it) says nothing about the old one.
  ${If} ${FileExists} "$INSTDIR\${name}.firesend-none"
    Delete "$INSTDIR\${name}"
    Delete "$INSTDIR\${name}.firesend-none"
  ${ElseIf} ${FileExists} "$INSTDIR\${name}.firesend-old"
    ${IfNot} ${FileExists} "$INSTDIR\${name}.firesend-new" ; the new one is in place
      Delete "$INSTDIR\${name}"
    ${EndIf}
    ${IfNot} ${FileExists} "$INSTDIR\${name}"
      Rename "$INSTDIR\${name}.firesend-old" "$INSTDIR\${name}"
    ${EndIf}
  ${EndIf}
!macroend

!macro DropOld name
  Delete "$INSTDIR\${name}.firesend-none"
  Delete "$INSTDIR\${name}.firesend-old"
!macroend

!macro EachProgram what
  !insertmacro ${what} "${EXE}"
  {{#each binaries}}
    !insertmacro ${what} "{{this}}"
  {{/each}}
  {{#each resources}}
    !insertmacro ${what} "{{this.[1]}}"
  {{/each}}
  !insertmacro ${what} "uninstall.exe"
!macroend

; Text on the stack.
Function Refuse
  !insertmacro EachProgram DropNew
  Pop $0
  MessageBox MB_OK|MB_ICONSTOP "$0" /SD IDOK
  Call BringBack
  SetErrorLevel 2
  Quit
FunctionEnd

!macro Refuse text
  Push "${text}"
  Call Refuse
!macroend

Section Checks
  Call NextStep
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call CheckFolder
    ${If} $R0 <> 1
      Call BringBack
      SetErrorLevel 2
      Quit
    ${EndIf}
    Call CloseRunning
    ${If} $R0 <> 1
      !insertmacro Refuse "FireSend is open and may have text you have not saved.$\r$\n$\r$\nClose it and start the setup again. Nothing was changed."
    ${EndIf}
    Call CheckFree
    ${If} $R0 <> 1
      !insertmacro Refuse "${IN_USE}"
    ${EndIf}
  ${EndIf}
  CreateDirectory "$INSTDIR"
  IntOp $1 {{estimated_size}} / 1024
  IntOp $1 $1 + 50
  System::Call 'kernel32::GetDiskFreeSpaceExW(w "$INSTDIR", *l.r2, p 0, p 0)i.r0'
  ${If} $0 <> 0
    System::Int64Op $2 / 1048576
    Pop $2
    ${If} $2 < $1
      !insertmacro Refuse "There is not enough free space: FireSend needs $1 MB, and $2 MB are free.$\r$\n$\r$\nNothing was changed."
    ${EndIf}
  ${EndIf}
SectionEnd

Section WebView2
  ; 0.0.0.0: it was there and has been removed.
  ReadRegStr $4 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${If} $4 == ""
  ${OrIf} $4 == "0.0.0.0"
    ReadRegStr $4 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${EndIf}
  ${If} $4 == ""
  ${OrIf} $4 == "0.0.0.0"
    ReadRegStr $4 HKCU "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${EndIf}
  ${If} $4 == "0.0.0.0"
    StrCpy $4 ""
  ${EndIf}
  ${If} $4 == ""
  ${AndIf} $UpdateMode <> 1
    GetDlgItem $0 $Page 3101
    SendMessage $0 ${WM_SETTEXT} 0 "STR:Getting Microsoft WebView2, which FireSend needs"
    ; Windows' own curl: NSISdl asks without encryption, also when the address says https, and this file is run.
    nsExec::Exec '"$SYSDIR\curl.exe" -fsSL --proto =https --retry 2 --connect-timeout 30 --speed-limit 1000 --speed-time 60 -o "$PLUGINSDIR\webview2.exe" "https://go.microsoft.com/fwlink/p/?LinkId=2124703"'
    Pop $0
    ${If} $0 != 0
      !insertmacro Refuse "FireSend needs Microsoft WebView2, which could not be downloaded ($0).$\r$\n$\r$\nCheck the internet connection and start the setup again."
    ${EndIf}
    StrCpy $1 "not started"
    ExecWait '"$PLUGINSDIR\webview2.exe" {{webview2_installer_args}} /install' $1
    ${If} $1 != 0
      !insertmacro Refuse "Microsoft WebView2, which FireSend needs, could not be installed (code $1)."
    ${EndIf}
  ${EndIf}
SectionEnd

; One that leads to another copy, a portable one for example, is left alone.
!macro RefreshShortcut path
  ${If} ${FileExists} "${path}"
    !insertmacro IsShortcutTarget "${path}" "$INSTDIR\FireSend Desktop.exe" ; the name of old versions
    Pop $0
    ${If} $0 = 1
      CreateShortcut "${path}" "$INSTDIR\${EXE}"
    ${EndIf}
    !insertmacro IsShortcutTarget "${path}" "$INSTDIR\${EXE}"
    Pop $0
    ${If} $0 = 1
      !insertmacro SetLnkAppUserModelId "${path}"
    ${EndIf}
  ${EndIf}
!macroend

Section Install
  Call NextStep
  SetOutPath $INSTDIR
  ClearErrors
  File "/oname=${EXE}.firesend-new" "{{main_binary_path}}"
  {{#each binaries}}
    File /a "/oname={{this}}.firesend-new" "{{no-escape @key}}"
  {{/each}}
  {{#each resources_dirs}}
    CreateDirectory "$INSTDIR\\{{this}}"
  {{/each}}
  {{#each resources}}
    File /a "/oname={{this.[1]}}.firesend-new" "{{no-escape @key}}"
  {{/each}}
  WriteUninstaller "$INSTDIR\uninstall.exe.firesend-new"
  ${If} ${Errors}
    !insertmacro Refuse "Not all files of FireSend could be written to $INSTDIR.$\r$\n$\r$\nNothing was changed."
  ${EndIf}
  Call NextStep

  ; A virus scanner that holds the new files back is noticed now, not at the first start.
  nsExec::Exec /TIMEOUT=30000 '"$INSTDIR\firesend.exe.firesend-new" --help'
  Pop $0
  ${If} $0 != 0
  ${OrIfNot} ${FileExists} "$INSTDIR\${EXE}.firesend-new"
    !insertmacro Refuse "Windows does not let the new files of FireSend start ($0). A virus scanner may have blocked them.$\r$\n$\r$\nAllow the folder $INSTDIR there, then start the setup again. Nothing was changed."
  ${EndIf}
  Call NextStep

  StrCpy $R0 1
  !insertmacro EachProgram PutInPlace
  ${If} $R0 <> 1
    !insertmacro EachProgram PutBack
    !insertmacro Refuse "The new files of FireSend could not be put in place, because another program holds them.$\r$\n$\r$\nStart the setup again in a moment."
  ${EndIf}
  !insertmacro EachProgram DropOld
  !insertmacro NSIS_HOOK_PREINSTALL
  ; Without the old servers and settings: they go now that the new program is there. /KEEP: not the program.
  ${If} $Action == "reinstall"
  ${AndIf} $Fresh = 1
    StrCpy $1 "not started"
    CopyFiles /SILENT "$INSTDIR\uninstall.exe" "$PLUGINSDIR\uninstall.exe"
    ExecWait '"$PLUGINSDIR\uninstall.exe" /S /UPDATE /KEEP /ALL /CLI="$INSTDIR\firesend.exe" _?=$INSTDIR' $1
    ${If} $1 != 0
      MessageBox MB_OK|MB_ICONEXCLAMATION "FireSend is installed, but your old servers and settings could not be deleted (code $1).$\r$\n$\r$\nYou can delete them in FireSend: Settings, Advanced, factory reset." /SD IDOK
    ${EndIf}
  ${EndIf}

  {{#each deep_link_protocols as |protocol| ~}}
    WriteRegStr HKCU "Software\Classes\\{{protocol}}" "URL Protocol" ""
    WriteRegStr HKCU "Software\Classes\\{{protocol}}" "" "URL:${BUNDLEID} protocol"
    WriteRegStr HKCU "Software\Classes\\{{protocol}}\DefaultIcon" "" "$\"$INSTDIR\${EXE}$\",0"
    WriteRegStr HKCU "Software\Classes\\{{protocol}}\shell\open\command" "" "$\"$INSTDIR\${EXE}$\" $\"%1$\""
  {{/each}}

  WriteRegStr HKCU "${MANUPRODUCTKEY}" "" $INSTDIR
  WriteRegStr HKCU "${UNINSTKEY}" "MainBinaryName" "${EXE}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${EXE}$\""
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "{{manufacturer}}"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" {{estimated_size}}

  ; An update refreshes the shortcuts that are there and makes no new ones.
  ; Nor does a repair write over one that is there: it can lead to another copy.
  ${If} $UpdateMode = 1
  ${OrIf} $NoShortcutMode = 1
    StrCpy $BoxState 0
  ${ElseIf} $Installed <> 1
  ${OrIfNot} ${FileExists} "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${EXE}"
  ${EndIf}
  ${If} $BoxState = 1
  ${AndIf} $Installed <> 1
    CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${EXE}"
  ${EndIf}
  !insertmacro RefreshShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  !insertmacro RefreshShortcut "$DESKTOP\${PRODUCTNAME}.lnk"
  Call NextStep
SectionEnd

; NSIS gave up by itself, with a full disk for example.
Function .onInstFailed
  !insertmacro Refuse "FireSend could not be written to $INSTDIR.$\r$\n$\r$\nLook at the free space there, then start the setup again."
FunctionEnd

Function .onInstSuccess
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    ${GetOptions} $CMDLINE "/R" $R0
    ${IfNot} ${Errors}
      ${GetOptions} $CMDLINE "/ARGS" $R0
      nsis_tauri_utils::RunAsUser "$INSTDIR\${EXE}" "$R0"
    ${EndIf}
  ${EndIf}
FunctionEnd

; ---- Uninstall -----------------------------------------------------------------------------------------------------

Function un.onInit
  ; Never with an empty path or a whole drive.
  StrLen $0 $INSTDIR
  ${If} $0 < 4
    Quit
  ${EndIf}
  Call un.ReadArguments
  ${If} $Cli == ""
    StrCpy $Cli "$INSTDIR\firesend.exe"
    !insertmacro OnlyOne "un."
  ${EndIf}
  ; This copy is a left-over and FireSend is installed somewhere else: the settings, links and entries belong to that one.
  ReadRegStr $4 HKCU "${UNINSTKEY}" "InstallLocation"
  StrCpy $0 $4 1
  ${If} $0 == '"'
    StrCpy $4 $4 -1 1
  ${EndIf}
  !insertmacro IsOurs ; also when a virus scanner took its program file
  StrCpy $1 $4 3
  ${If} $1 != ""
  ${AndIfNot} ${FileExists} "$1*.*" ; on a drive that is not connected
    StrCpy $0 1
  ${EndIf}
  ${If} $0 = 1
  ${AndIf} $4 != $INSTDIR
    StrCpy $Other $4
  ${EndIf}
FunctionEnd

Function un.onGUIInit
  Call un.GuiInit
FunctionEnd

Function un.StartPage
  ${If} $PassiveMode = 1
    Abort
  ${EndIf}
  nsDialogs::Create 1018
  Pop $Page
  SetCtlColors $Page ${INK} ${BG}
  !insertmacro Flame 14
  !insertmacro Text "Uninstall FireSend?" 20 138 520 38 $TitleFont ${INK}
  !insertmacro Text "Files you downloaded stay where they are." 20 176 520 20 $TextFont ${MUTED}
  ${If} $Other == ""
    !insertmacro CheckBox "un." "Also delete my saved servers, passwords, settings and history" 70 226 420 1
  ${Else}
    !insertmacro Text "FireSend is also in $Other. That copy and its settings stay." 20 220 520 40 $TextFont ${MUTED}
  ${EndIf}
  Push "Uninstall"
  Call un.ShowPrimary
  nsDialogs::Show
FunctionEnd

Function un.StartLeave
  StrCpy $DeleteAppDataCheckboxState 0
  ${If} $Other == ""
    ${NSD_GetState} $Box $DeleteAppDataCheckboxState
  ${EndIf}
  Call un.CloseRunning
  ${If} $R0 <> 1
    Abort
  ${EndIf}
  ${If} $DeleteAppDataCheckboxState = 1
    Call un.AskAboutEdits
    ${If} $R0 <> 1
      Abort
    ${EndIf}
  ${EndIf}
  Call un.CheckFree
  ${If} $R0 <> 1
    MessageBox MB_OK|MB_ICONSTOP "${IN_USE}" /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

Function un.PaintButtons
  Call un.PaintPrimary
FunctionEnd

Function un.BusyPage
  StrCpy $R8 "Removing FireSend"
  Call un.Busy
  !insertmacro Step 1 "Removing the program"
  ${If} $DeleteAppDataCheckboxState = 1
    !insertmacro Step 2 "Deleting servers, passwords, settings and history"
  ${Else}
    !insertmacro Step 2 "Keeping your servers and settings"
  ${EndIf}
  !insertmacro Step 3 "Removing shortcuts and links"
  !insertmacro Step 4 "Cleaning up"
FunctionEnd

Function un.DonePage
  ${If} $PassiveMode = 1
    Abort
  ${EndIf}
  nsDialogs::Create 1018
  Pop $Page
  SetCtlColors $Page ${INK} ${BG}
  !insertmacro LogoAt 18
  !insertmacro Text "FireSend is removed" 20 140 520 38 $TitleFont ${INK}
  !insertmacro Text "$Note" 20 184 520 120 $TextFont ${MUTED}
  Push "Close"
  Call un.ShowPrimary
  !insertmacro AllowClose
  nsDialogs::Show
FunctionEnd

!macro DeleteShortcut path
  !insertmacro IsShortcutTarget "${path}" "$INSTDIR\${EXE}"
  Pop $0
  ${If} $0 = 1
    !insertmacro UnpinShortcut "${path}"
    Delete "${path}"
  ${EndIf}
!macroend

; The passwords are in the Windows password store; only the app knows which ones belong to a database.
!macro Forget folder
  ${If} ${FileExists} "${folder}\firesend-desktop.sqlite"
    !insertmacro HasLink "un." "${folder}" ; a folder that leads somewhere else can be another copy's
    ${If} $0 = 0
      nsExec::Exec /TIMEOUT=600000 '"$Cli" forget-everything --db "${folder}\firesend-desktop.sqlite"' ; many servers take a while
      Pop $0
      ${If} $0 != 0
        StrCpy $PasswordsLeft 1
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro StillThere folder
  ${If} ${FileExists} "${folder}\*.*"
    StrCpy $R3 "$R3 ${folder}"
  ${EndIf}
!macroend

Section Uninstall
  SetAutoClose true
  Call un.NextStep
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call un.CloseRunning
    ${If} $R0 = 1
      Call un.CheckFree
    ${EndIf}
    ${If} $R0 <> 1
      SetErrorLevel 2
      Quit
    ${EndIf}
  ${EndIf}

  ${GetOptions} $CMDLINE "/KEEP" $Keep
  ${If} ${Errors}
    StrCpy $Keep 0
    Delete "$INSTDIR\${EXE}"
  ${Else}
    StrCpy $Keep 1
  ${EndIf}
  ${If} $Keep = 0
  ${AndIf} ${FileExists} "$INSTDIR\${EXE}"
    MessageBox MB_OK|MB_ICONSTOP "FireSend could not be removed, because Windows still uses it.$\r$\n$\r$\nTry again in a moment. Nothing was deleted." /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}

  ; Connections, settings and history go only when the box was ticked or /ALL says so: a silent uninstall and the
  ; one before an update keep them.
  StrCpy $Note "Your servers and settings are kept for the next time."
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
    StrCpy $DeleteAppDataCheckboxState 0
    ${If} $Fresh = 1
      StrCpy $DeleteAppDataCheckboxState 1
    ${EndIf}
  ${EndIf}
  ${If} $Other != ""
    StrCpy $DeleteAppDataCheckboxState 0
    StrCpy $Note "The other copy and its settings are still there."
  ${EndIf}
  Call un.NextStep
  ${If} $Other == ""
  ${AndIf} $UpdateMode <> 1
    ; FireSend in the settings of AI apps: it would start a program that is gone.
    nsExec::Exec /TIMEOUT=60000 '"$Cli" forget-assistants "$INSTDIR"'
    Pop $R4
  ${Else}
    StrCpy $R4 0
  ${EndIf}
  ${If} $DeleteAppDataCheckboxState = 1
    StrCpy $Note "Nothing of it is left on this PC."
    nsExec::Exec /TIMEOUT=60000 '"$Cli" forget-proxy'
    Pop $0
    ${If} $0 != 0
      StrCpy $PasswordsLeft 1
    ${EndIf}
    !insertmacro Forget "$APPDATA\${BUNDLEID}"
    !insertmacro Forget "$LOCALAPPDATA\FireSendDesktop"
    !insertmacro Forget "$INSTDIR\data"
    ; The browser part of the app lets go of its files a moment after the app has ended.
    ${For} $1 1 20
      Delete "$LOCALAPPDATA\${BUNDLEID}\EBWebView\lockfile"
      ${IfNot} ${FileExists} "$LOCALAPPDATA\${BUNDLEID}\EBWebView\lockfile"
        ${Break}
      ${EndIf}
      Sleep 200
    ${Next}
  ${EndIf}

  ${If} $Keep = 0
    {{#each resources}}
      Delete "$INSTDIR\\{{this.[1]}}"
    {{/each}}
    {{#each binaries}}
      Delete "$INSTDIR\\{{this}}"
    {{/each}}
    Delete "$INSTDIR\uninstall.exe"
  ${EndIf}

  Call un.NextStep
  {{#each deep_link_protocols as |protocol| ~}}
    ReadRegStr $R7 HKCU "Software\Classes\\{{protocol}}\shell\open\command" ""
    ${If} $R7 == "$\"$INSTDIR\${EXE}$\" $\"%1$\""
      DeleteRegKey HKCU "Software\Classes\\{{protocol}}"
    ${EndIf}
  {{/each}}

  ${If} $UpdateMode <> 1
    !insertmacro DeleteShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    !insertmacro DeleteShortcut "$DESKTOP\${PRODUCTNAME}.lnk"
  ${EndIf}
  ${If} $Other == ""
    ${If} $UpdateMode <> 1
      !insertmacro DeleteAppUserModelId
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
    ${EndIf}
    DeleteRegKey HKCU "${UNINSTKEY}"
  ${EndIf}
  ${If} $DeleteAppDataCheckboxState = 1
    DeleteRegKey HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\${BUNDLEID}"
  ${EndIf}

  Call un.NextStep
  SetOutPath $TEMP
  !insertmacro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
    StrCpy $R3 ""
    !insertmacro StillThere "$APPDATA\${BUNDLEID}"
    !insertmacro StillThere "$LOCALAPPDATA\${BUNDLEID}"
    !insertmacro StillThere "$LOCALAPPDATA\FireSendDesktop"
    ${If} ${FileExists} "$INSTDIR\data\firesend-desktop.sqlite"
      StrCpy $R3 "$R3 $INSTDIR\data\firesend-desktop.sqlite"
    ${EndIf}
    ${If} $R3 != ""
      StrCpy $Note "Not deleted, because it is in use or holds a link to another folder:$R3"
    ${EndIf}
    ${If} $PasswordsLeft = 1
      ${If} $R3 == ""
        StrCpy $Note ""
      ${EndIf}
      StrCpy $Note "$Note Saved passwords may still be in the Windows Credential Manager."
    ${EndIf}
  ${EndIf}
  ${If} $Keep = 1
    ${If} $R3 != ""
    ${OrIf} $PasswordsLeft = 1
      SetErrorLevel 1 ; the setup says so
    ${EndIf}
  ${ElseIf} ${FileExists} "$INSTDIR\firesend.exe"
    ${If} $Note == "Nothing of it is left on this PC."
      StrCpy $Note ""
    ${EndIf}
    StrCpy $Note "$Note firesend.exe is still in use. Delete it after a restart: $INSTDIR"
  ${ElseIf} ${FileExists} "$INSTDIR\*.*"
  ${AndIf} $UpdateMode <> 1
    StrCpy $Note "$Note Files that do not belong to FireSend are still in $INSTDIR."
  ${EndIf}
  ${If} $R4 != 0
    StrCpy $Note "$Note FireSend may still be in the settings of an AI app."
  ${EndIf}
  Call un.NextStep
SectionEnd
