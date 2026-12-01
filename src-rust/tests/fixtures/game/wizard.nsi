; 真正的交互向导：故意默认 C:，宿主不能猜静默参数或把退出零当成安装成功。
Unicode true
Name "SSMT4 Fixture"
Caption "SSMT4 Fixture Setup"
OutFile "${OUTPUT}"
RequestExecutionLevel user
InstallDir "C:\星海 Windows"
Page directory
Page instfiles
AutoCloseWindow true
SilentInstall normal

Section
    SetOutPath "$INSTDIR\客户端\Win 64"
    ClearErrors
!ifdef ADJACENT
    ; 安装器所在目录必须保留相邻文件的原名，两卷不能各自单独解开。
    CopyFiles /SILENT "$EXEDIR\payload.bin" "$OUTDIR\example.exe"
!else
    FileOpen $0 "$OUTDIR\example.exe" w
    FileWrite $0 "game executable data"
    FileClose $0
!endif
    IfErrors 0 +2
    SetErrorLevel 3
SectionEnd
