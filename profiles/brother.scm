; Build-time profile: brother (MAYPHUS_PROFILE=brother)
; Layered over core/life.scm; keeps all shared safety gates.

(fact owner "Brother")
(fact language "en")

(tools-deny scm_save scm_eval job_enqueue)
(self-evolve false)
