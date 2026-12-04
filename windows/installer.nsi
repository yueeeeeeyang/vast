Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"

Name "Vast ${VAST_VERSION}"
OutFile "${SETUP_EXE}"
InstallDir "$PROGRAMFILES64\Vast"
RequestExecutionLevel admin
AllowSkipFiles off
CRCCheck force
SetCompressor /SOLID lzma

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\VastEditor"
!define FILE_VERB "Software\Classes\*\shell\OpenWithVast"
!define MUI_ICON "${VAST_ICON}"
!define MUI_UNICON "${VAST_ICON}"
VIProductVersion "${FILE_VERSION}"
VIAddVersionKey "ProductName" "Vast"
VIAddVersionKey "ProductVersion" "${VAST_VERSION}"
VIAddVersionKey "FileVersion" "${VAST_VERSION}"
VIAddVersionKey "FileDescription" "Vast 文本编辑器安装程序"
VIAddVersionKey "LegalCopyright" "Vast contributors"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

!macro SetupContext
  ; 同时启动升级和卸载会互相改写程序与菜单，整个变更只允许一个进程执行。
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Global\VastEditor.Install") p.r0 ?e'
  Pop $1
  ${If} $0 = 0
  ${OrIf} $1 = 183
    MessageBox MB_OK|MB_ICONSTOP "另一个安装或卸载操作正在进行，或无法获取安装锁。" /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
  SetRegView 64
  SetShellVarContext all
  StrCpy $INSTDIR "$PROGRAMFILES64\Vast"
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "此安装包需要 64 位 Windows。" /SD IDOK
    Abort
  ${EndIf}
  !insertmacro SetupContext
FunctionEnd

Section "Vast"
  SetOutPath "$INSTDIR"
  ClearErrors
  ${If} ${FileExists} "$INSTDIR\FiraCode-OFL.txt"
    Delete "$INSTDIR\FiraCode-OFL.txt"
    ${If} ${Errors}
      MessageBox MB_OK|MB_ICONSTOP "无法清理旧版字体许可证，请关闭占用该文件的程序后重试。" /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${EndIf}
  File /oname=vast.exe "${VAST_EXE}"
  File /oname=vast.ico "${VAST_ICON}"
  File "../assets/fonts/JetBrainsMono-OFL.txt"
  File "../assets/fonts/Sarasa-OFL.txt"
  File "../assets/licenses/Seti-MIT.txt"
  File "../assets/licenses/jcdc-MIT.txt"
  File /oname=egui_term-MIT.txt "../vendor/egui_term/LICENSE"
  File "../assets/licenses/alacritty_terminal-Apache-2.0.txt"
  ClearErrors
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "Vast"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${VAST_VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" '"$INSTDIR\vast.ico"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
  CreateShortcut "$SMPROGRAMS\Vast.lnk" "$INSTDIR\vast.exe" "" "$INSTDIR\vast.ico"

  ; 文件通用谓词涵盖没有扩展名的文件，保持 Windows 的各扩展名默认关联。
  WriteRegStr HKLM "${FILE_VERB}" "" "使用 Vast 打开"
  WriteRegStr HKLM "${FILE_VERB}" "Icon" '"$INSTDIR\vast.ico"'
  WriteRegStr HKLM "${FILE_VERB}" "MultiSelectModel" "Document"
  WriteRegStr HKLM "${FILE_VERB}\command" "" '"$INSTDIR\vast.exe" "%1"'
  IfErrors 0 registered
    MessageBox MB_OK|MB_ICONSTOP "无法写入 Vast 的系统安装信息。请重新运行安装包。" /SD IDOK
    Abort
  registered:
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Function un.onInit
  !insertmacro SetupContext
FunctionEnd

!macro RemoveOwnedKey KEY
  DeleteRegKey HKLM "${KEY}"
  ${If} ${Errors}
    ; NSIS 对“已经不存在”和“无权删除”返回同一标记，重试时用原生错误码区分。
    System::Call 'advapi32::RegOpenKeyExW(p 0x80000002, w "${KEY}", i 0, i 0x20119, *p .r1) i.r0'
    ${If} $0 = 0
      System::Call 'advapi32::RegCloseKey(p r1)'
    ${EndIf}
    ${If} $0 != 2
    ${AndIf} $0 != 3
      MessageBox MB_OK|MB_ICONSTOP "无法清理 Vast 的注册表项：${KEY}。请重试卸载。" /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
    ClearErrors
  ${EndIf}
!macroend

Section "Uninstall"
  ; 遇到仍在使用的程序时保留卸载入口，便于用户关闭窗口后重试。
  ClearErrors
  Delete "$INSTDIR\vast.exe"
  IfErrors removal_failed
  Delete "$INSTDIR\vast.ico"
  Delete "$INSTDIR\JetBrainsMono-OFL.txt"
  Delete "$INSTDIR\Sarasa-OFL.txt"
  Delete "$INSTDIR\Seti-MIT.txt"
  Delete "$INSTDIR\jcdc-MIT.txt"
  Delete "$INSTDIR\egui_term-MIT.txt"
  Delete "$INSTDIR\alacritty_terminal-Apache-2.0.txt"
  Delete "$SMPROGRAMS\Vast.lnk"
  IfErrors 0 remove_menu
  removal_failed:
    MessageBox MB_OK|MB_ICONSTOP "无法删除 Vast 程序文件，请关闭 Vast 后重试。" /SD IDOK
    SetErrorLevel 1
    Abort
  remove_menu:
  !insertmacro RemoveOwnedKey "${FILE_VERB}"
  !insertmacro RemoveOwnedKey "${UNINSTALL_KEY}"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  Delete "$INSTDIR\uninstall.exe"
  ; 保留安装目录中任何不属于 Vast 的文件。
  RMDir "$INSTDIR"
SectionEnd
