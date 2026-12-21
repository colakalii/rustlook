; Rustlook NSIS hooks: remember the language picked in the installer so the app
; starts in the same language (read by src/language.rs).
!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Rustlook" "InstallerLanguage" "$LANGUAGE"
!macroend
