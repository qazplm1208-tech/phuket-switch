; 由 package-windows.ps1 在独占暂存目录中编译。无提权、无联网、无安装完成自动启动。
Unicode true
RequestExecutionLevel user
ManifestDPIAware true
CRCCheck force
SetCompressor /FINAL zlib
SetCompress force
SetDatablockOptimize on
ShowInstDetails show
ShowUninstDetails show
!include "package.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "x64.nsh"
!include "MUI2.nsh"

!define PRODUCT "Phuket Switch Native"
!define DEST "$LOCALAPPDATA\Programs\${PRODUCT}"
!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\Phuket.Switch.Native"
!define OWNER "Phuket.Switch.Native.NSIS.User.1"
!define LINK "$SMPROGRAMS\${PRODUCT}.lnk"
!define MUI_ICON "icon.ico"
!define MUI_UNICON "icon.ico"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "${PRODUCT} ${VERSION}"
!ifdef PORTABLE
    !define OUTPUT "Phuket.Switch.Native.${VERSION}.exe"
    !define MUI_WELCOMEPAGE_TEXT "这是离线便携解压版。请选择新的空文件夹，不会创建卸载登记、快捷方式或安装标记。"
    Name "${PRODUCT} 便携版"
    InstallDir "$EXEDIR\Phuket Switch Native ${VERSION}"
!else
    !define OUTPUT "Phuket.Switch.Native.Setup.${VERSION}.exe"
    !define MUI_WELCOMEPAGE_TEXT "仅安装到当前用户的本地程序目录，与 Phuket Switch 1.x 并存。$\r$\n$\r$\n升级前请正常退出原生版。安装器不会强制结束进程、修改客户端设置或清理用户数据。"
    Name "${PRODUCT}"
    InstallDir "${DEST}"
!endif
OutFile "${OUTPUT}"
VIProductVersion "${NUMERIC_VERSION}"
VIAddVersionKey /LANG=2052 "ProductName" "${PRODUCT}"
VIAddVersionKey /LANG=2052 "CompanyName" "Phuket Switch"
VIAddVersionKey /LANG=2052 "FileDescription" "${PRODUCT} 中文离线安装程序"
VIAddVersionKey /LANG=2052 "OriginalFilename" "${OUTPUT}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "Phuket Switch"
!insertmacro MUI_PAGE_WELCOME
!ifdef PORTABLE
    !insertmacro MUI_PAGE_DIRECTORY
!endif
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!ifndef PORTABLE
    !insertmacro MUI_UNPAGE_CONFIRM
    !insertmacro MUI_UNPAGE_INSTFILES
!endif
!insertmacro MUI_LANGUAGE "SimpChinese"

Var Stage
Var Mutex
Var Digest
Var CheckPath
Var IsUpgrade
Var Completed
Var Failure
!ifndef PORTABLE
Var Expected
Var PrevVersion
Var PrevMain
Var PrevDl
Var PrevCrt
Var PrevCrt1
Var PrevFfmpeg
Var PrevFfprobe
Var PrevUninstall
Var UninstallHash
Var RegistryTouched
!endif
Var PathKind

!macro Refuse TEXT
    SetErrorLevel 2
    MessageBox MB_OK|MB_ICONSTOP "${TEXT}" /SD IDOK
    Abort
!macroend

!macro Init
    SetShellVarContext current
    SetRegView 64
    ${IfNot} ${RunningX64}
        !insertmacro Refuse "该版本需要 64 位 Windows。"
    ${EndIf}
    !ifdef SPEC_ONLY
        !insertmacro Refuse "这是不可安装的静态验收包，不包含可用的下载器。"
    !endif
    System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\Phuket.Switch.Native.User.Install") p.r0 ?e'
    Pop $1
    StrCpy $Mutex $0
    ${If} $Mutex == 0
    ${OrIf} $1 == 183
        !insertmacro Refuse "另一项原生版安装或卸载正在进行，请稍后重试。"
    ${EndIf}
!macroend

Function .onInit
    !insertmacro Init
FunctionEnd

!ifndef PORTABLE
Function un.onInit
    !insertmacro Init
FunctionEnd
!endif

; 文件、目录、不存在分别返回 1、2、0。拒绝链接、目录联接和无法判断的对象。
!macro CommonFunctions P
Function ${P}Inspect
    StrCpy $0 $CheckPath
    System::Call 'kernel32::GetFileAttributesW(w r0) i.r1 ?e'
    Pop $2
    StrCpy $PathKind 0
    ${If} $1 == -1
        ${If} $2 != 2
        ${AndIf} $2 != 3
            !insertmacro Refuse "无法检查安装路径，已停止操作。"
        ${EndIf}
        Return
    ${EndIf}
    IntOp $2 $1 & 0x400
    ${If} $2 != 0
        !insertmacro Refuse "安装路径包含符号链接或目录联接，已停止操作。"
    ${EndIf}
    IntOp $2 $1 & 0x10
    ${If} $2 == 0
        StrCpy $PathKind 1
    ${Else}
        StrCpy $PathKind 2
    ${EndIf}
FunctionEnd

Function ${P}CheckRoot
    ; 首次安装时目标尚不存在；NSIS 的 GetFullPathName 会尝试展开已有目录的长名而失败。
    ; 先由系统规范化路径字符串，不创建目录。仍需逐层检查链接，并在建目录后复查。
    StrCpy $2 $INSTDIR
    System::Call 'kernel32::GetFullPathNameW(w r2, i ${NSIS_MAX_STRLEN}, w .r0, p 0) i.r1'
    ${If} $1 == 0
    ${OrIf} $1 >= ${NSIS_MAX_STRLEN}
    ${OrIf} $0 != $INSTDIR
        !insertmacro Refuse "安装路径不是规范的本地目录。"
    ${EndIf}
    StrCpy $0 $INSTDIR 2 1
    ${If} $0 != ":\"
        !insertmacro Refuse "请选择本地磁盘的子目录。"
    ${EndIf}
    StrLen $0 $INSTDIR
    ${If} $0 < 4
    ${OrIf} $0 > 190
        !insertmacro Refuse "不能安装到磁盘根目录或过长的路径。"
    ${EndIf}
    !ifndef PORTABLE
        ${If} $INSTDIR != "${DEST}"
            !insertmacro Refuse "当前用户安装版只允许安装在本用户的 Programs\Phuket Switch Native 目录。"
        ${EndIf}
    !else
        ${If} $INSTDIR == "${DEST}"
            !insertmacro Refuse "便携版不能解压到安装版目录。"
        ${EndIf}
    !endif
    StrCpy $R8 "$INSTDIR\resources\bin"
    ${Do}
        StrCpy $CheckPath $R8
        Call ${P}Inspect
        ${If} $PathKind == 1
            !insertmacro Refuse "目标目录已被普通文件占用。"
        ${EndIf}
        ${GetParent} "$R8" $R8
        StrLen $R9 $R8
    ${LoopWhile} $R9 > 2
FunctionEnd

; 通过只读句柄逐块计算 SHA-256。安装器不依赖外部脚本、证书工具或网络。
Function ${P}Hash
    StrCpy $Digest ""
    StrCpy $0 $CheckPath
    System::Call 'kernel32::CreateFileW(w r0, i 0x80000000, i 1, p 0, i 3, i 0x08000000, p 0) p.r1'
    StrCmp $1 -1 hash_done
    System::Call 'advapi32::CryptAcquireContextW(*p .r2, p 0, p 0, i 24, i 0xF0000000) i.r5'
    StrCmp $5 0 hash_close
    System::Call 'advapi32::CryptCreateHash(p r2, i 0x800c, p 0, i 0, *p .r3) i.r5'
    StrCmp $5 0 hash_release
    System::Alloc 65536
    Pop $4
    StrCmp $4 0 hash_destroy
hash_read:
    System::Call 'kernel32::ReadFile(p r1, p r4, i 65536, *i .r6, p 0) i.r5'
    StrCmp $5 0 hash_free
    StrCmp $6 0 hash_finish
    System::Call 'advapi32::CryptHashData(p r3, p r4, i r6, i 0) i.r5'
    StrCmp $5 0 hash_free hash_read
hash_finish:
    System::Call 'advapi32::CryptGetHashParam(p r3, i 2, p r4, *i 32, i 0) i.r5'
    StrCmp $5 0 hash_free
    System::Call 'crypt32::CryptBinaryToStringW(p r4, i 32, i 0x4000000c, w .r7, *i 65) i.r5'
    StrCmp $5 0 hash_free
    StrLen $5 $7
    StrCmp $5 64 0 hash_free
    StrCpy $Digest $7
hash_free:
    System::Free $4
hash_destroy:
    System::Call 'advapi32::CryptDestroyHash(p r3)'
hash_release:
    System::Call 'advapi32::CryptReleaseContext(p r2, i 0)'
hash_close:
    System::Call 'kernel32::CloseHandle(p r1)'
hash_done:
FunctionEnd

!ifndef PORTABLE
; 只向 Windows 重启管理器登记目标主程序，查询占用情况，不调用关闭或重启 API。
; 即使程序刚把 /S /D=... 交给安装器，也要等原进程退出后再开始替换。
Function ${P}WaitForApplication
    System::Call 'rstrtmgr::RmStartSession(*i .r0, i 0, w .r1) i.r2'
    StrCmp $2 0 0 app_done
    StrCpy $3 "$INSTDIR\phuket-switch.exe"
    System::Call '*(&w1024 r3) p.r4'
    StrCmp $4 0 app_end_session
    System::Call '*(p r4) p.r5'
    StrCmp $5 0 app_free_string
    System::Call 'rstrtmgr::RmRegisterResources(i r0, i 1, p r5, i 0, p 0, i 0, p 0) i.r2'
    System::Free $5
    StrCmp $2 0 0 app_free_string
    StrCpy $3 120
app_poll:
    System::Call 'rstrtmgr::RmGetList(i r0, *i .r6, *i 0, p 0, *i .r7) i.r2'
    StrCmp $2 234 0 app_free_string
    StrCmp $6 0 app_free_string
    ${If} $3 == 120
        DetailPrint "等待此目录的 Phuket Switch Native 正常退出…"
    ${EndIf}
    Sleep 1000
    IntOp $3 $3 - 1
    StrCmp $3 0 0 app_poll
    System::Free $4
    System::Call 'rstrtmgr::RmEndSession(i r0)'
    !insertmacro Refuse "等待原生版退出超时，原文件未变更。"
app_free_string:
    System::Free $4
app_end_session:
    System::Call 'rstrtmgr::RmEndSession(i r0)'
app_done:
FunctionEnd

; 已安装的程序只有在退出并释放映像和使用中的文件后才能独占打开。只打开，不写入。
Function ${P}WaitForExit
    StrCpy $0 $CheckPath
    StrCpy $3 120
    ${Do}
        System::Call 'kernel32::CreateFileW(w r0, i 0x40000000, i 0, p 0, i 3, i 0x80, p 0) p.r1 ?e'
        Pop $2
        ${If} $1 != -1
            System::Call 'kernel32::CloseHandle(p r1)'
            Return
        ${EndIf}
        ${If} $2 != 32
        ${AndIf} $2 != 33
        ${AndIf} $2 != 5
            !insertmacro Refuse "无法独占访问原生版文件，未替换或删除文件。"
        ${EndIf}
        ${If} $3 == 120
            DetailPrint "等待原生版和相关下载、音视频任务正常退出…"
        ${EndIf}
        Sleep 1000
        IntOp $3 $3 - 1
    ${LoopWhile} $3 > 0
    !insertmacro Refuse "原生版仍在运行或程序文件被占用。请退出后重试，原文件未变更。"
FunctionEnd

Function ${P}CheckOwned
    Call ${P}Inspect
    ${If} $PathKind != 1
    ${OrIf} $Expected == ""
        !insertmacro Refuse "原目录缺少安装凭据或受管文件，已停止操作。"
    ${EndIf}
    Call ${P}WaitForExit
    Call ${P}Hash
    ${If} $Digest == ""
    ${OrIf} $Digest != $Expected
        !insertmacro Refuse "原生版文件与本机安装记录不符，不会覆盖或删除未知文件。"
    ${EndIf}
FunctionEnd
!endif
!macroend
!insertmacro CommonFunctions ""
!ifndef PORTABLE
!insertmacro CommonFunctions "un."
!endif

!macro OwnedFile P REL KEY CACHE
    ReadRegStr ${CACHE} HKCU "${ARP}" "Hash.${KEY}"
    StrCpy $CheckPath "$INSTDIR\${REL}"
    StrCpy $Expected ${CACHE}
    Call ${P}CheckOwned
!macroend

!macro CheckExisting P
    ReadRegStr $0 HKCU "${ARP}" "Owner"
    ReadRegStr $1 HKCU "${ARP}" "InstallLocation"
    ReadRegStr $PrevVersion HKCU "${ARP}" "DisplayVersion"
    ${If} $0 != "${OWNER}"
    ${OrIf} $1 != $INSTDIR
    ${OrIf} $PrevVersion == ""
        !insertmacro Refuse "原目录不是此用户安装的 Phuket Switch Native。未修改任何文件。"
    ${EndIf}
    StrCpy $CheckPath "$INSTDIR\native-install.json"
    StrCpy $Expected "${HASH_MARKER}"
    Call ${P}CheckOwned
    Call ${P}WaitForApplication
    !insertmacro OwnedFile "${P}" "phuket-switch.exe" "Main" $PrevMain
    !insertmacro OwnedFile "${P}" "resources\bin\phuket-dl.exe" "Dl" $PrevDl
    !insertmacro OwnedFile "${P}" "resources\bin\ffmpeg.exe" "Ffmpeg" $PrevFfmpeg
    !insertmacro OwnedFile "${P}" "resources\bin\ffprobe.exe" "Ffprobe" $PrevFfprobe
    !insertmacro OwnedFile "${P}" "vcruntime140.dll" "Crt" $PrevCrt
    !insertmacro OwnedFile "${P}" "vcruntime140_1.dll" "Crt1" $PrevCrt1
    !insertmacro OwnedFile "${P}" "resources\bin\vcruntime140.dll" "Crt" $PrevCrt
    !insertmacro OwnedFile "${P}" "resources\bin\vcruntime140_1.dll" "Crt1" $PrevCrt1
    !insertmacro OwnedFile "${P}" "Uninstall.exe" "Uninstall" $PrevUninstall
!macroend

Function CheckEmpty
    StrCpy $CheckPath "$INSTDIR"
    Call Inspect
    ${If} $PathKind == 2
        ClearErrors
        FindFirst $0 $1 "$INSTDIR\*"
        ${If} ${Errors}
            !insertmacro Refuse "无法检查目标目录是否为空。"
        ${EndIf}
        ${Do}
            ${If} $1 != "."
            ${AndIf} $1 != ".."
            ${AndIf} $1 != ""
                FindClose $0
                !insertmacro Refuse "目标目录非空且没有有效安装记录。请保留原文件并改用空目录。"
            ${EndIf}
            ClearErrors
            FindNext $0 $1
        ${LoopUntil} ${Errors}
        FindClose $0
        ClearErrors
    ${EndIf}
FunctionEnd

!macro CheckNew REL HASH
    StrCpy $CheckPath "$Stage\${REL}"
    Call Hash
    ${If} $Digest != "${HASH}"
        StrCpy $Failure "安装资源校验失败：${REL}"
        Goto cleanup_failed
    ${EndIf}
!macroend

; 先在同一卷的独占暂存目录内保留旧文件，全部成功后才清理。
!macro KeepOld REL KEY HASH
    ClearErrors
    Rename "$INSTDIR\${REL}" "$Stage\old.${KEY}"
    IfErrors rollback
    StrCpy $CheckPath "$Stage\old.${KEY}"
    Call Hash
    StrCmp $Digest "${HASH}" 0 rollback
!macroend

!macro Place REL BIT
    ClearErrors
    Rename "$Stage\${REL}" "$INSTDIR\${REL}"
    IfErrors rollback
    IntOp $Completed $Completed | ${BIT}
!macroend

!macro Undo REL BIT HASH
    IntOp $R8 $Completed & ${BIT}
    ${If} $R8 != 0
        StrCpy $CheckPath "$INSTDIR\${REL}"
        Call Hash
        ${If} $Digest == "${HASH}"
            Delete "$INSTDIR\${REL}"
        ${EndIf}
    ${EndIf}
!macroend

!macro RestoreOld REL KEY
    ${If} ${FileExists} "$Stage\old.${KEY}"
        ClearErrors
        Rename "$Stage\old.${KEY}" "$INSTDIR\${REL}"
        ${If} ${Errors}
            StrCpy $Failure "回滚时有文件被占用，旧文件保留在 $Stage，请勿删除。"
        ${EndIf}
    ${EndIf}
!macroend

!ifndef PORTABLE
!macro Receipts REV MAIN DL FFMPEG FFPROBE UNINSTALL CRT CRT1
    WriteRegStr HKCU "${ARP}" "DisplayVersion" "${REV}"
    WriteRegStr HKCU "${ARP}" "Hash.Main" "${MAIN}"
    WriteRegStr HKCU "${ARP}" "Hash.Dl" "${DL}"
    WriteRegStr HKCU "${ARP}" "Hash.Ffmpeg" "${FFMPEG}"
    WriteRegStr HKCU "${ARP}" "Hash.Ffprobe" "${FFPROBE}"
    WriteRegStr HKCU "${ARP}" "Hash.Uninstall" "${UNINSTALL}"
    WriteRegStr HKCU "${ARP}" "Hash.Crt" "${CRT}"
    WriteRegStr HKCU "${ARP}" "Hash.Crt1" "${CRT1}"
!macroend

!macro RemoveRegistration
    DeleteRegValue HKCU "${ARP}" "Hash.Main"
    DeleteRegValue HKCU "${ARP}" "Hash.Dl"
    DeleteRegValue HKCU "${ARP}" "Hash.Ffmpeg"
    DeleteRegValue HKCU "${ARP}" "Hash.Ffprobe"
    DeleteRegValue HKCU "${ARP}" "Hash.Uninstall"
    DeleteRegValue HKCU "${ARP}" "Hash.Crt"
    DeleteRegValue HKCU "${ARP}" "Hash.Crt1"
    DeleteRegValue HKCU "${ARP}" "Hash.Shortcut"
    DeleteRegValue HKCU "${ARP}" "DisplayVersion"
    DeleteRegValue HKCU "${ARP}" "DisplayName"
    DeleteRegValue HKCU "${ARP}" "DisplayIcon"
    DeleteRegValue HKCU "${ARP}" "InstallLocation"
    DeleteRegValue HKCU "${ARP}" "Publisher"
    DeleteRegValue HKCU "${ARP}" "UninstallString"
    DeleteRegValue HKCU "${ARP}" "QuietUninstallString"
    DeleteRegValue HKCU "${ARP}" "NoModify"
    DeleteRegValue HKCU "${ARP}" "NoRepair"
    DeleteRegValue HKCU "${ARP}" "Owner"
    ClearErrors
    EnumRegValue $0 HKCU "${ARP}" 0
    ${If} ${Errors}
        DeleteRegKey /ifempty HKCU "${ARP}"
    ${EndIf}
!macroend
!endif

Function CleanupStaged
    SetOutPath "$TEMP"
    Delete "$Stage\phuket-switch.exe"
    Delete "$Stage\resources\bin\phuket-dl.exe"
    Delete "$Stage\resources\bin\ffmpeg.exe"
    Delete "$Stage\resources\bin\ffprobe.exe"
    Delete "$Stage\vcruntime140.dll"
    Delete "$Stage\vcruntime140_1.dll"
    Delete "$Stage\resources\bin\vcruntime140.dll"
    Delete "$Stage\resources\bin\vcruntime140_1.dll"
    !ifndef PORTABLE
        Delete "$Stage\Uninstall.exe"
        Delete "$Stage\native-install.json"
        Delete "$Stage\shortcut.lnk"
    !endif
    RMDir "$Stage\resources\bin"
    RMDir "$Stage\resources"
    RMDir "$Stage"
FunctionEnd

Section "Phuket Switch Native"
    SetOverwrite off
    Call CheckRoot
    StrCpy $IsUpgrade 0
    StrCpy $Completed 0
    StrCpy $Failure "文件替换失败，已停止操作。请关闭程序后重试。"
    !ifndef PORTABLE
        StrCpy $RegistryTouched 0
        ClearErrors
        ReadRegStr $0 HKCU "${ARP}" "Owner"
        ${If} $0 == "${OWNER}"
            StrCpy $IsUpgrade 1
            !insertmacro CheckExisting ""
        ${Else}
            ClearErrors
            EnumRegValue $0 HKCU "${ARP}" 0
            ${IfNot} ${Errors}
                !insertmacro Refuse "卸载登记已被其他应用使用，已停止安装。"
            ${EndIf}
            ClearErrors
            EnumRegKey $0 HKCU "${ARP}" 0
            ${IfNot} ${Errors}
                !insertmacro Refuse "检测到未知的卸载登记，已停止安装。"
            ${EndIf}
        ${EndIf}
    !endif
    ${If} $IsUpgrade == 0
        Call CheckEmpty
    ${EndIf}
    ClearErrors
    CreateDirectory "$INSTDIR"
    ${If} ${Errors}
        !insertmacro Refuse "无法创建目标目录。"
    ${EndIf}
    Call CheckRoot
    StrCpy $Stage "$INSTDIR\.phuket-native-stage"
    StrCpy $0 $Stage
    System::Call 'kernel32::CreateDirectoryW(w r0, p 0) i.r1'
    ${If} $1 == 0
        !insertmacro Refuse "暂存目录已存在或不可写。请先检查上一次安装的恢复文件。"
    ${EndIf}
    ClearErrors
    SetOutPath "$Stage"
    File "payload\phuket-switch.exe"
    File "payload\vcruntime140.dll"
    File "payload\vcruntime140_1.dll"
    !ifndef PORTABLE
        File "native-install.json"
        WriteUninstaller "$Stage\Uninstall.exe"
    !endif
    SetOutPath "$Stage\resources\bin"
    File "payload\resources\bin\phuket-dl.exe"
    File "payload\resources\bin\ffmpeg.exe"
    File "payload\resources\bin\ffprobe.exe"
    File "payload\resources\bin\vcruntime140.dll"
    File "payload\resources\bin\vcruntime140_1.dll"
    SetOutPath "$INSTDIR"
    IfErrors cleanup_failed
    DetailPrint "正在校验随包组件…"
    !insertmacro CheckNew "phuket-switch.exe" "${HASH_APP}"
    !insertmacro CheckNew "resources\bin\phuket-dl.exe" "${HASH_DL}"
    !insertmacro CheckNew "resources\bin\ffmpeg.exe" "${HASH_FFMPEG}"
    !insertmacro CheckNew "resources\bin\ffprobe.exe" "${HASH_FFPROBE}"
    !insertmacro CheckNew "vcruntime140.dll" "${HASH_CRT}"
    !insertmacro CheckNew "vcruntime140_1.dll" "${HASH_CRT1}"
    !insertmacro CheckNew "resources\bin\vcruntime140.dll" "${HASH_CRT}"
    !insertmacro CheckNew "resources\bin\vcruntime140_1.dll" "${HASH_CRT1}"
    !ifndef PORTABLE
        !insertmacro CheckNew "native-install.json" "${HASH_MARKER}"
        StrCpy $CheckPath "$Stage\Uninstall.exe"
        Call Hash
        StrCmp $Digest "" cleanup_failed
        StrCpy $UninstallHash $Digest
    !endif
    Call CheckRoot
    ClearErrors
    CreateDirectory "$INSTDIR\resources\bin"
    IfErrors cleanup_failed
    !ifndef PORTABLE
        ${If} $IsUpgrade == 1
            ; 先移开主程序，防止切换过程中客户端再次启动。
            !insertmacro KeepOld "phuket-switch.exe" "main" "$PrevMain"
            !insertmacro KeepOld "resources\bin\phuket-dl.exe" "dl" "$PrevDl"
            !insertmacro KeepOld "resources\bin\ffmpeg.exe" "ffmpeg" "$PrevFfmpeg"
            !insertmacro KeepOld "resources\bin\ffprobe.exe" "ffprobe" "$PrevFfprobe"
            !insertmacro KeepOld "vcruntime140.dll" "crt" "$PrevCrt"
            !insertmacro KeepOld "vcruntime140_1.dll" "crt1" "$PrevCrt1"
            !insertmacro KeepOld "resources\bin\vcruntime140.dll" "dlcrt" "$PrevCrt"
            !insertmacro KeepOld "resources\bin\vcruntime140_1.dll" "dlcrt1" "$PrevCrt1"
            !insertmacro KeepOld "native-install.json" "marker" "${HASH_MARKER}"
            !insertmacro KeepOld "Uninstall.exe" "uninstall" "$PrevUninstall"
        ${EndIf}
    !endif
    !insertmacro Place "vcruntime140.dll" 64
    !insertmacro Place "vcruntime140_1.dll" 128
    !insertmacro Place "resources\bin\vcruntime140.dll" 256
    !insertmacro Place "resources\bin\vcruntime140_1.dll" 512
    !insertmacro Place "resources\bin\phuket-dl.exe" 1
    !insertmacro Place "resources\bin\ffmpeg.exe" 2
    !insertmacro Place "resources\bin\ffprobe.exe" 4
    !ifndef PORTABLE
        !insertmacro Place "native-install.json" 8
        !insertmacro Place "Uninstall.exe" 16
    !endif
    !insertmacro Place "phuket-switch.exe" 32
    !ifndef PORTABLE
        StrCpy $RegistryTouched 1
        ClearErrors
        ${If} $IsUpgrade == 0
            WriteRegStr HKCU "${ARP}" "Owner" "${OWNER}"
            WriteRegStr HKCU "${ARP}" "DisplayName" "${PRODUCT}"
            WriteRegStr HKCU "${ARP}" "Publisher" "Phuket Switch"
            WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
            WriteRegStr HKCU "${ARP}" "DisplayIcon" "$INSTDIR\phuket-switch.exe,0"
            WriteRegStr HKCU "${ARP}" "UninstallString" '$\"$INSTDIR\Uninstall.exe$\"'
            WriteRegStr HKCU "${ARP}" "QuietUninstallString" '$\"$INSTDIR\Uninstall.exe$\" /S'
            WriteRegDWORD HKCU "${ARP}" "NoModify" 1
            WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
        ${EndIf}
        !insertmacro Receipts "${VERSION}" "${HASH_APP}" "${HASH_DL}" "${HASH_FFMPEG}" "${HASH_FFPROBE}" "$UninstallHash" "${HASH_CRT}" "${HASH_CRT1}"
        IfErrors rollback

        ; 快捷方式单独校验归属。名称已被使用时跳过，不覆盖也不接管。
        ${If} $IsUpgrade == 0
        ${AndIfNot} ${FileExists} "${LINK}"
            ClearErrors
            CreateShortcut "$Stage\shortcut.lnk" "$INSTDIR\phuket-switch.exe" "" "$INSTDIR\phuket-switch.exe" 0
            ${IfNot} ${Errors}
                StrCpy $CheckPath "$Stage\shortcut.lnk"
                Call Hash
                ${If} $Digest != ""
                    ClearErrors
                    Rename "$Stage\shortcut.lnk" "${LINK}"
                    ${IfNot} ${Errors}
                        WriteRegStr HKCU "${ARP}" "Hash.Shortcut" "$Digest"
                    ${EndIf}
                ${EndIf}
            ${EndIf}
        ${EndIf}
        ${If} $IsUpgrade == 1
            Delete "$Stage\old.main"
            Delete "$Stage\old.dl"
            Delete "$Stage\old.ffmpeg"
            Delete "$Stage\old.ffprobe"
            Delete "$Stage\old.crt"
            Delete "$Stage\old.crt1"
            Delete "$Stage\old.dlcrt"
            Delete "$Stage\old.dlcrt1"
            Delete "$Stage\old.marker"
            Delete "$Stage\old.uninstall"
        ${EndIf}
    !endif
    Call CleanupStaged
    ClearErrors
    SetErrorLevel 0
    Goto finished

rollback:
    DetailPrint "正在恢复已替换的程序文件…"
    !insertmacro Undo "phuket-switch.exe" 32 "${HASH_APP}"
    !insertmacro Undo "resources\bin\phuket-dl.exe" 1 "${HASH_DL}"
    !insertmacro Undo "resources\bin\ffmpeg.exe" 2 "${HASH_FFMPEG}"
    !insertmacro Undo "resources\bin\ffprobe.exe" 4 "${HASH_FFPROBE}"
    !insertmacro Undo "vcruntime140.dll" 64 "${HASH_CRT}"
    !insertmacro Undo "vcruntime140_1.dll" 128 "${HASH_CRT1}"
    !insertmacro Undo "resources\bin\vcruntime140.dll" 256 "${HASH_CRT}"
    !insertmacro Undo "resources\bin\vcruntime140_1.dll" 512 "${HASH_CRT1}"
    !ifndef PORTABLE
        !insertmacro Undo "native-install.json" 8 "${HASH_MARKER}"
        !insertmacro Undo "Uninstall.exe" 16 "$UninstallHash"
        ${If} $IsUpgrade == 1
            !insertmacro RestoreOld "resources\bin\phuket-dl.exe" "dl"
            !insertmacro RestoreOld "resources\bin\ffmpeg.exe" "ffmpeg"
            !insertmacro RestoreOld "resources\bin\ffprobe.exe" "ffprobe"
            !insertmacro RestoreOld "vcruntime140.dll" "crt"
            !insertmacro RestoreOld "vcruntime140_1.dll" "crt1"
            !insertmacro RestoreOld "resources\bin\vcruntime140.dll" "dlcrt"
            !insertmacro RestoreOld "resources\bin\vcruntime140_1.dll" "dlcrt1"
            !insertmacro RestoreOld "native-install.json" "marker"
            !insertmacro RestoreOld "Uninstall.exe" "uninstall"
            !insertmacro RestoreOld "phuket-switch.exe" "main"
            ${If} $RegistryTouched == 1
                !insertmacro Receipts "$PrevVersion" "$PrevMain" "$PrevDl" "$PrevFfmpeg" "$PrevFfprobe" "$PrevUninstall" "$PrevCrt" "$PrevCrt1"
            ${EndIf}
        ${ElseIf} $RegistryTouched == 1
            !insertmacro RemoveRegistration
        ${EndIf}
    !endif
cleanup_failed:
    Call CleanupStaged
    ${If} $IsUpgrade == 0
        RMDir "$INSTDIR\resources\bin"
        RMDir "$INSTDIR\resources"
    ${EndIf}
    SetErrorLevel 2
    MessageBox MB_OK|MB_ICONSTOP "$Failure" /SD IDOK
    Abort
finished:
SectionEnd

!ifndef PORTABLE
Section "Uninstall"
    Call un.CheckRoot
    !insertmacro CheckExisting "un."
    SetOutPath "$TEMP"
    ; 保留用户自己创建或更改的同名快捷方式。只删除完整匹配的安装记录。
    ReadRegStr $Expected HKCU "${ARP}" "Hash.Shortcut"
    ${If} $Expected != ""
    ${AndIf} ${FileExists} "${LINK}"
        StrCpy $CheckPath "${LINK}"
        Call un.Inspect
        ${If} $PathKind == 1
            Call un.Hash
            ${If} $Digest == $Expected
                Delete "${LINK}"
            ${EndIf}
        ${EndIf}
    ${EndIf}
    ClearErrors
    Delete "$INSTDIR\phuket-switch.exe"
    Delete "$INSTDIR\resources\bin\phuket-dl.exe"
    Delete "$INSTDIR\resources\bin\ffmpeg.exe"
    Delete "$INSTDIR\resources\bin\ffprobe.exe"
    Delete "$INSTDIR\vcruntime140.dll"
    Delete "$INSTDIR\vcruntime140_1.dll"
    Delete "$INSTDIR\resources\bin\vcruntime140.dll"
    Delete "$INSTDIR\resources\bin\vcruntime140_1.dll"
    Delete "$INSTDIR\native-install.json"
    Delete "$INSTDIR\Uninstall.exe"
    ${If} ${Errors}
        !insertmacro Refuse "部分文件未能移除，请关闭占用程序后重试。未删除用户数据。"
    ${EndIf}
    !insertmacro RemoveRegistration
    ; 仅尝试移除空目录，不递归、不接触数据目录和客户端设置。
    RMDir "$INSTDIR\resources\bin"
    RMDir "$INSTDIR\resources"
    RMDir "$INSTDIR"
    ClearErrors
    SetErrorLevel 0
SectionEnd
!endif
