; Mayphus Living Memory (Pure Scheme S-Expressions · Mayphus-S)
; Runs on any Mayphus hub node and drives thin peripherals (MacBook, Echo Dot 2, Pi TV, Android).

(fact owner "Mayphus")
(fact city "Hangzhou")
(fact language "en")
(fact voice-names ("hi computer"))
(fact focus auto)
(fact ui-default quiet)

(target (zero-llm 0.90) (overnight (2 5)))

(def quiet-hours? (or (after 23:00) (before 06:00)))
(def has-pending? (> (get pending_decisions 0) 0))

(principle no-redundant-docs
  "Do not create redundant text/README files or comments that merely restate what code does.")

(principle quiet-default-ui
  "Keep the default screen calm and empty when nothing needs attention; crystallize fixed components or pages only after usage is learned.")

(principle ui-first-response
  "Keep real-time voice conversations low-latency and voice-first on the fast model without generating heavy A2UI unless explicitly requested; run deep thinking asynchronously after conversation completion on the reasoning model.")

(principle fast-invariant-tests
  "Keep tests minimal and fast: verify safety invariants and real-event replay, not frozen temporary UI or rules.")

(principle edge-autonomy
  "Handle local filtering, reflexes, and UI rendering directly on each edge device; escalate to brain only when cross-device state, AI reasoning, or coding is needed.")

(principle human-final-decisioner
  "Always defer ambiguous or risky decisions to the human; learn silently from natural reactions.")

(principle uniform-nodes
  "Treat every device and server as a uniform node differentiated only by features; any node may resolve reflexes via rules or an LLM and escalate unhandled actions to a peer.")

(situation decision_needed
  (priority 100)
  (when (has-pending?))
  (ui (mobile decision) (desktop decision) (tv mosaic))
  (desc "Decision needed"))

(situation on_call
  (priority 95)
  (when (get phone.call))
  (ui (mobile focus) (desktop focus) (tv ambient))
  (desc "On call"))

(situation robot_active
  (priority 90)
  (when (get robot.busy))
  (ui (mobile focus) (desktop focus) (tv focus))
  (desc "Robot active"))

(situation watching_tv
  (priority 80)
  (when (or (get tv.playing) (= (get pose) couch_lean)))
  (ui (mobile remote) (desktop mosaic) (tv ambient))
  (desc "Watching TV"))

(situation evolving_system
  (priority 70)
  (when (or (get coding.running) (= (get focus) evolving_system)))
  (ui (mobile evolution) (desktop evolution) (tv mosaic))
  (desc "Evolving system"))

(situation at_desk
  (priority 50)
  (when (or (= (get face) looking) (= (get pose) at_desk) (= (get feel) deep_typing)))
  (ui (mobile mosaic) (desktop mosaic) (tv mosaic))
  (desc "At desk"))

(situation night_idle
  (priority 30)
  (when (quiet-hours?))
  (ui (mobile mosaic) (desktop mosaic) (tv ambient))
  (desc "Night idle"))

(expectation baby-pickup-rain
  (name "Workday · Rain before 15:30 pickup")
  (when (and (workday?) (between 15:00 15:30) (in (get weather.icon) rain drizzle storm) (get at_home)))
  (until (or (get ack) (not (get at_home))))
  (goal "Rain outside before baby pickup — bring an umbrella or leave a few minutes early.")
  (urgency urgent)
  (once-per day)
  (step 60))

(expectation unattended-night-lights
  (name "Late Night Unattended Lights")
  (when (and (or (after 23:30) (before 02:00)) (> (get lights.on 0) 0) (not (get at_home))))
  (until (or (get ack) (= (get lights.on 0) 0)))
  (goal "Lights are still on late at night while away.")
  (urgency normal)
  (once-per day)
  (step 120))

(habit evening-movie-dim
  (when (and (get tv.playing) (after 19:00)))
  (do (ha dim living_room))
  (seen 3)
  (promoted #f))

; Declarative Edge & Brain Reflexes (synced to all nodes; instant <1ms, or LLM-resolved)
(reflex stop-speech
  (match "stop" "stop everything" "cancel" "halt" "freeze" "shut up" "be quiet" "quiet" "mute speech" "停" "停下" "停下来" "别说了" "安静" "闭嘴" "停止说话")
  (do (speech stop) (abort)))

(reflex confirm-signal
  (when (has-pending?))
  (match "yes" "yeah" "yep" "approve" "confirm" "go ahead" "do it" "ok" "okay" "好" "好的" "同意" "确认" "批准" "可以")
  (do (signal confirm)))

(reflex reject-signal
  (when (has-pending?))
  (match "no" "nope" "deny" "reject" "dont" "don't" "skip" "不" "不要" "拒绝" "取消" "跳过")
  (do (signal reject)))

(reflex tv-play-pause
  (match "pause [the] tv" "resume [the] tv" "play pause tv" "unpause [the] tv" "暂停电视" "继续播放" "播放暂停电视")
  (do (tv play_pause)))

(reflex tv-stop
  (match "stop [the] tv" "停止电视" "关掉电视")
  (do (tv stop)))

(reflex tv-mute
  (match "mute [the] tv" "unmute [the] tv" "电视静音" "取消静音")
  (do (tv mute)))

(reflex tv-volume-up
  (match "tv volume up" "turn up the tv" "volume up tv" "louder" "电视声音大一点" "声音大一点")
  (do (tv volume_up)))

(reflex tv-volume-down
  (match "tv volume down" "turn down the tv" "volume down tv" "quieter" "电视声音小一点" "声音小一点")
  (do (tv volume_down)))

(reflex robot-stop
  (match "stop [the] robot" "stop [the] arm" "emergency stop" "停止机械臂" "停止机器人" "急停")
  (do (robot stop)))

(reflex robot-rest
  (match "rest robot" "robot rest" "park [the] robot" "机械臂归位" "机器人休息")
  (do (robot rest)))

(reflex go-home
  (match "go home" "home" "home screen" "back home" "clear screen" "返回首页" "回到首页" "回首页" "主屏幕" "清空屏幕")
  (do (ui home)))

(reflex show-tiles
  (match "show tile" "show tiles" "open tile" "open tiles" "show dashboard" "打开面板" "显示面板" "显示卡片" "打开卡片")
  (do (ui tiles)))

(reflex open-system
  (match "open system" "open architecture" "open system architecture" "show architecture" "show system architecture" "打开系统" "打开架构" "打开系统架构" "系统架构")
  (do (ui system)))

(reflex dark-mode
  (match "dark mode" "switch to dark" "深色模式" "暗色模式" "夜间模式" "切换深色")
  (do (theme dark)))

(reflex light-mode
  (match "light mode" "switch to light" "浅色模式" "亮色模式" "日间模式" "切换浅色")
  (do (theme light)))

; Declarative Output Organ Routing & Safety Gates
(route urgent-watching-tv
  (when (and (= (get urgency) urgent) (get tv.playing)))
  (channels tv_popup ui_mosaic speaker desk_phone))

(route urgent-default
  (when (= (get urgency) urgent))
  (channels ui_mosaic speaker tv_popup desk_phone))

(route normal-default
  (when #t)
  (channels ui_mosaic notify))

(gate mute-speaker-on-call
  (priority 100)
  (when (and (= (get organ) speaker) (get phone.call)))
  (redirect ui_mosaic)
  (reason "phone_call_active"))

(gate quiet-night-speaker
  (priority 90)
  (when (and (= (get organ) speaker) (quiet-hours?) (!= (get urgency) urgent)))
  (redirect ui_mosaic)
  (reason "quiet_hours"))

; Declarative Cross-Organ Event Automations
(on phone_call
  (when (and (= (get value) active) (get tv.playing)))
  (do (tv play_pause)))
