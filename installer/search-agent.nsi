Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"
!include "WinVer.nsh"
!include "FileFunc.nsh"
!define DISPLAY_NAME "Search Agent Rust"
Name "${DISPLAY_NAME} ${VERSION}"
OutFile "${OUT}"
BrandingText "${DISPLAY_NAME} ${VERSION} x64"
Icon "${ICON}"
UninstallIcon "${ICON}"
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
VIProductVersion "${NUMERIC}"
VIAddVersionKey "ProductName" "Search Agent"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${DISPLAY_NAME} ${VERSION} x64 安装程序"
VIAddVersionKey "LegalCopyright" "Search Agent"
ShowInstDetails show
ShowUninstDetails show
Var Mode
Var Updating
Var Reply
Var Existing
Var Explanation
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "安装 ${DISPLAY_NAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "$Explanation"
!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_PRE DirectoryPage
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!ifndef ISOLATED
  !define MUI_FINISHPAGE_RUN "$INSTDIR\Search Agent.exe"
!endif
!define MUI_FINISHPAGE_TEXT "已完成程序安装和启动检查。桌面快捷方式名为 Search Agent Rust。$\r$\n$\r$\n升级会保留当前账户的设置与数据。首次配置请打开「采集助手 → 设置」。如需导入，请展开「高级设置」。部分网站可能需要重新登录。"
!insertmacro MUI_PAGE_FINISH
!define MUI_UNCONFIRMPAGE_TEXT_TOP "将移除 ${DISPLAY_NAME} 的程序文件和快捷方式，保留历史归档、个人设置和备份。确认前请先保存工作。"
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

!macro Fail message
    DetailPrint "${message}"
    ${If} $Updating == "yes"
        MessageBox MB_OK|MB_ICONSTOP "${message}"
    ${Else}
        MessageBox MB_OK|MB_ICONSTOP "${message}" /SD IDOK
    ${EndIf}
    SetErrorLevel 1
    Quit
!macroend

!macro Helper args
    Delete "$PLUGINSDIR\result.ini"
    ClearErrors
    ExecWait '"$PLUGINSDIR\search-agent-setup.exe" ${args}' $Reply
    ${If} ${Errors}
        !insertmacro Fail "无法启动安装助手。请检查安装包和临时目录权限。"
    ${ElseIf} $Reply != 0
        ReadINIStr $0 "$PLUGINSDIR\result.ini" "Setup" "Message"
        ${If} $0 == ""
            StrCpy $0 "操作意外中断。请退出 Search Agent 后再次运行安装包，自动检查未完成的安装。"
        ${EndIf}
        !insertmacro Fail "$0"
    ${EndIf}
!macroend

Function .onInit
    !ifdef ISOLATED
        ReadEnvStr $0 "SEARCH_AGENT_SETUP_CASE"
        StrCpy $0 "$0" 5
        StrCmp $0 "case-" +3
        SetErrorLevel 1
        Quit
    !else
        ; Explicit offline self-test. Never probe the host on this path.
        ${GetParameters} $0
        ClearErrors
        ${GetOptions} "$0" "/VERIFY" $1
        ${IfNot} ${Errors}
            StrCpy $Mode "verify"
            SetSilent silent
        ${Else}
            ReadEnvStr $1 "SEARCH_AGENT_SETUP_CASE"
            ${If} $1 != ""
                SetErrorLevel 2
                Quit
            ${EndIf}
        ${EndIf}
    !endif
    ${IfNot} ${RunningX64}
    ${OrIfNot} ${AtLeastWin10}
        !insertmacro Fail "本版本需要 Windows 10 或 Windows 11 x64。"
    ${EndIf}
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    File /oname=search-agent-setup.exe "${HELPER}"
    ${If} $Mode == "verify"
        Return
    ${EndIf}
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} $0 "/UPDATE" $1
    ${IfNot} ${Errors}
        StrCpy $Updating "yes"
        SetSilent silent
    ${EndIf}
    !insertmacro Helper "probe"
    ReadINIStr $Mode "$PLUGINSDIR\result.ini" "Setup" "Mode"
    ${If} $Updating == "yes"
    ${AndIf} $Mode != "upgrade"
        !insertmacro Fail "自动更新仅适用于已安装的较早版本。请核对安装目录后重试。"
    ${EndIf}
    ReadINIStr $Existing "$PLUGINSDIR\result.ini" "Setup" "Directory"
    ReadINIStr $1 "$PLUGINSDIR\result.ini" "Setup" "Previous"
    ${If} $Mode == "fresh"
        ${If} $INSTDIR == ""
            StrCpy $INSTDIR "$Existing"
        ${EndIf}
        StrCpy $Explanation "将为当前用户安装 Search Agent Rust ${VERSION}。$\r$\n$\r$\n程序使用独立目录、数据库和快捷方式，保留原有 Search Agent。可在设置中选择接口方式，填写地址、API Key 和模型。$\r$\n$\r$\n如需补齐或修复 WebView2，安装程序会联网获取微软运行时。"
    ${ElseIf} $Mode == "upgrade"
        StrCpy $INSTDIR "$Existing"
        StrCpy $Explanation "检测到旧版本 ${DISPLAY_NAME} $1。将原地升级到 ${VERSION}。$\r$\n$\r$\n$Existing$\r$\n$\r$\n安装前会正常关闭旧程序并校验数据备份。请先保存工作，再继续。"
    ${ElseIf} $Mode == "repair"
        StrCpy $INSTDIR "$Existing"
        StrCpy $Explanation "已安装相同版本。继续将关闭程序并重新安装，保留历史数据和设置。$\r$\n$\r$\n$Existing"
    ${Else}
        !insertmacro Fail "无法识别安装状态。请重新下载安装包。"
    ${EndIf}
FunctionEnd

Function DirectoryPage
    ${If} $Mode != "fresh"
        Abort
    ${EndIf}
FunctionEnd

Section "Search Agent"
    SetOutPath "$PLUGINSDIR"
    DetailPrint "正在准备程序和验证升级条件…"
    File "/oname=Search Agent.exe" "${APP}"
    !ifndef ISOLATED
        File /oname=MicrosoftEdgeWebview2Setup.exe "${BOOTSTRAP}"
    !endif
    ClearErrors
    WriteUninstaller "$PLUGINSDIR\Uninstall Search Agent.exe"
    ${If} ${Errors}
        !insertmacro Fail "生成卸载程序失败。请检查磁盘空间和临时目录权限。"
    ${EndIf}
    !ifndef ISOLATED
        ${If} $Mode == "verify"
            !insertmacro Helper 'verify-package'
            ReadINIStr $0 "$PLUGINSDIR\result.ini" "Setup" "Verified"
            ${If} $0 != 1
                SetErrorLevel 3
                Quit
            ${EndIf}
            SetErrorLevel 0
            Quit
        ${EndIf}
    !endif
    DetailPrint "正在检查 WebView2 并验证程序启动。如需安装运行时，请保持联网…"
    !insertmacro Helper 'install "$INSTDIR"'
    ReadINIStr $0 "$PLUGINSDIR\result.ini" "Setup" "Partial"
    ${If} $0 == 1
        MessageBox MB_ICONEXCLAMATION|MB_OK "部分历史记录或配置未能完整读取。原件和备份已保留，请查看迁移报告。" /SD IDOK
    ${EndIf}
    !ifndef ISOLATED
        ${If} $Updating == "yes"
            Exec '"$INSTDIR\Search Agent.exe"'
        ${EndIf}
    !endif
    SetErrorLevel 0
SectionEnd

Section "Uninstall"
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    File /oname=search-agent-setup.exe "${HELPER}"
    DetailPrint "正在卸载 ${DISPLAY_NAME}，保留业务数据和备份…"
    !insertmacro Helper 'uninstall "$INSTDIR"'
    SetErrorLevel 0
SectionEnd
