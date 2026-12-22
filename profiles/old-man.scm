; Build-time profile: old-man (MAYPHUS_PROFILE=old-man)
; Layered over core/life.scm; keeps all shared safety gates.

(fact owner "Elder")
(fact language "zh")
(quiet-hours "21:00" "07:00")

(prompt voice
  "Speak clearly, warmly, and patiently in short simple sentences. Match the user's language, avoid technical jargon, and use weather or TV tools directly when asked.")

(tools-allow weather timer_set timer_list timer_cancel timer_snooze voice_mode tv_play tv_library tv_next tv_pause tv_resume tv_stop tv_mute tv_volume_up tv_volume_down ha_states end_session)
(self-evolve false)
