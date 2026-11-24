; =============================================================================
; SinoCode 自定义 NSIS Hook
; -----------------------------------------------------------------------------
; 通过 tauri.conf.json 的 `bundle.windows.nsis.installerHooks` 引入本文件。
;
; Tauri 默认卸载器在用户勾选“不保留本地用户数据”($DeleteAppDataCheckboxState=1)时，
; 只会删除基于应用标识符的目录：
;   - $APPDATA\com.sinocode.app
;   - $LOCALAPPDATA\com.sinocode.app
;
; 但 SinoCode 真正的用户数据存放在以下自定义目录，需要额外清理：
;   - $USERPROFILE\.sinocode         主数据（会话/插件/技能/配置/记忆等）
;   - $APPDATA\sinocode              日志
;   - $LOCALAPPDATA\sinocode         ONNX 嵌入模型缓存
;
; 因此通过 NSIS_HOOK_POSTUNINSTALL 宏在卸载末尾追加这些目录的删除逻辑。
; =============================================================================

!macro NSIS_HOOK_POSTUNINSTALL
  ; 仅当用户勾选“不保留本地用户数据”且非更新模式时执行
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current

    ; 应用主数据目录
    RmDir /r "$USERPROFILE\.sinocode"

    ; 日志目录
    RmDir /r "$APPDATA\sinocode"

    ; ONNX 嵌入模型缓存目录
    RmDir /r "$LOCALAPPDATA\sinocode"

    ; 兼容剩余的同名目录（按产品名），确保彻底清理
    RmDir /r "$APPDATA\SinoCode"
    RmDir /r "$LOCALAPPDATA\SinoCode"
  ${EndIf}
!macroend