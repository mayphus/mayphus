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
    (peer-call "tv_pause" (dict))))
