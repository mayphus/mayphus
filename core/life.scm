; Mayphus Living Memory (Pure Scheme S-Expressions · Mayphus-S)
; Runs on any Mayphus hub node and drives thin peripherals (MacBook, Echo Dot 2, Pi TV, Android).

(fact owner "Mayphus")
(fact city "Hangzhou")
(fact language "en")
(fact voice-names ("hi computer"))
(fact focus auto)
(fact ui-default quiet)

(quiet-hours "23:00" "06:00")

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

(principle simplicity-budget
  "Keep the Rust core small and calm: prefer reusing existing primitives or expressing behavior in .scm over adding new Rust modules, sync endpoints, or default voice tools; live with shipped changes on real hardware before stacking new subsystems.")

; Declarative Output Organ Safety Gates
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
(on "bus:phone_call"
  (when (= (json-get event "value") "active")
    (peer-call "tv_control" (dict "action" "pause"))))

; Instant Local Voice Reflexes (exact normalized transcript match)
(reflex tv-pause
  (match "pause [the] tv" "暂停电视")
  (do (peer-call "tv_control" (dict "action" "pause"))))

(reflex tv-resume
  (match "resume [the] tv" "unpause [the] tv" "继续播放")
  (do (peer-call "tv_control" (dict "action" "resume"))))

(reflex tv-play-pause
  (match "play pause tv" "播放暂停电视")
  (do (peer-call "tv_control" (dict "action" "play_pause"))))

(reflex tv-stop
  (match "stop [the] tv" "停止电视" "关掉电视")
  (do (peer-call "tv_control" (dict "action" "stop"))))

(reflex tv-mute
  (match "mute [the] tv" "unmute [the] tv" "电视静音" "取消静音")
  (do (peer-call "tv_control" (dict "action" "mute"))))

(reflex tv-volume-up
  (match "tv volume up" "turn up the tv" "volume up tv" "louder" "电视声音大一点" "声音大一点")
  (do (peer-call "tv_control" (dict "action" "volume_up"))))

(reflex tv-volume-down
  (match "tv volume down" "turn down the tv" "volume down tv" "quieter" "电视声音小一点" "声音小一点")
  (do (peer-call "tv_control" (dict "action" "volume_down"))))

(reflex tv-next
  (match "next episode" "next video" "next on [the] tv" "下一集" "下一个")
  (do (peer-call "tv_control" (dict "action" "next"))))

; Recursive Self-Improvement Policy (GEPA traces + DGM archive + SAVER safety floor)
; Layer 0 (immutable in Rust): auth, output gates, eval harness, auto-rollback.
; Layer 1 (auto-apply after eval passes): prompt, reflex, fact, principle.
; Layer 2/3 (human decision required): rule, tool, on, every, code proposals.
(rsi
  (window-hours 2 5)
  (min-episodes 5)
  (max-proposals-per-day 2)
  (rollback-error-delta 0.15)
  (auto-apply prompt reflex fact principle)
  (require-decision rule tool on every code))

(prompt evolve
  "You are Mayphus's reflective self-improvement optimizer (GEPA + DGM). Analyze execution traces, tool errors, user interruptions, and past evolution outcomes (what helped vs what rolled back or was rejected). Propose ONLY minimal, surgical top-level Scheme additions/updates that fix recurring real friction without breaking existing rules or safety gates. If no clear high-confidence gain exists, reply NO_CHANGE.")
