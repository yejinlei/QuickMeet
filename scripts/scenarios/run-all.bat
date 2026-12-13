@echo off
REM ============================================================================
REM QuickMeet 应用场景一键运行器（Windows 批处理）
REM 用法: run-all.bat [场景号 1..9]
REM   不带参数: 列出 9 大场景
REM   例: run-all.bat 3   -> MCU 混流
REM 等价入口: scripts\scenarios\run-all.ps1
REM ============================================================================
setlocal

if "%~1"=="" (
    echo QuickMeet 应用场景一键运行器
    echo 用法: run-all.bat [场景号 1..9]
    echo.
    echo  1 = 1:1 点对点互通验证
    echo  2 = 多人会议 SFU 转发
    echo  3 = 多人会议 MCU 混流
    echo  4 = 屏幕共享/白板/投票
    echo  5 = SIP 电话互通（预留）
    echo  6 = 集群横向扩展
    echo  7 = 录制 + AI 纪要
    echo  8 = 外网穿透接入
    echo  9 = E2EE 加密会议
    echo.
    echo 例: run-all.bat 3
    exit /b 0
)

set SCEN=%~1
REM 校验 1-9
set VALID=0
for %%n in (1 2 3 4 5 6 7 8 9) do if "%SCEN%"=="%%n" set VALID=1
if not "%VALID%"=="1" (
    echo 无效场景号: %SCEN%（应为 1-9） 1>&2
    exit /b 1
)

echo == 运行场景 %SCEN% ==
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0run-all.ps1" -Scenario %SCEN%
exit /b %ERRORLEVEL%

endlocal
