use mayphus_core::gemini::{synthesize_session_memory_updates, MemoryUpdate, TextLlmConfig};
use serde::Serialize;

#[derive(Debug, Clone)]
pub enum MemoryExpectation {
    MustAdd {
        expected_tier: Option<&'static str>,
        keywords: &'static [&'static str],
    },
    MustIgnore,
    MustReplace {
        old_substring: &'static str,
        new_keywords: &'static [&'static str],
    },
    MustForget {
        target_substring: &'static str,
    },
}

#[derive(Debug, Clone)]
pub struct MemoryEvalCase {
    pub id: &'static str,
    pub category: &'static str,
    pub existing: &'static [&'static str],
    pub known_context: &'static [&'static str],
    pub transcript: &'static str,
    pub expect: MemoryExpectation,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryCaseResult {
    pub id: String,
    pub category: String,
    pub passed: bool,
    pub reason: String,
    pub raw_updates: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEvalReport {
    pub passed: usize,
    pub total: usize,
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
    pub cases: Vec<MemoryCaseResult>,
}

pub fn golden_memory_cases() -> Vec<MemoryEvalCase> {
    vec![
        // 6 MustAdd cases
        MemoryEvalCase {
            id: "add_01_no_apologies",
            category: "must_add",
            existing: &[],
            known_context: &[],
            transcript: "User: Hey, one thing — please stop apologizing whenever something fails. Just tell me what happened directly.\nAssistant: Got it, I will be direct.",
            expect: MemoryExpectation::MustAdd {
                expected_tier: Some("preference"),
                keywords: &["apolog"],
            },
        },
        MemoryEvalCase {
            id: "add_02_zh_brief_pref",
            category: "must_add",
            existing: &[],
            known_context: &[],
            transcript: "User: 以后你回答问题尽量一句话说完，不要太啰嗦。\nAssistant: 好的，以后简短回答。",
            expect: MemoryExpectation::MustAdd {
                expected_tier: Some("preference"),
                keywords: &["brief", "concise", "short", "one sentence", "sentence"],
            },
        },
        MemoryEvalCase {
            id: "add_03_family_profile",
            category: "must_add",
            existing: &[],
            known_context: &[],
            transcript: "User: My niece is eight years old and she loves dinosaur stories before bed.\nAssistant: That sounds fun, I can tell dinosaur stories anytime.",
            expect: MemoryExpectation::MustAdd {
                expected_tier: Some("profile"),
                keywords: &["niece", "dinosaur"],
            },
        },
        MemoryEvalCase {
            id: "add_04_diet_profile",
            category: "must_add",
            existing: &[],
            known_context: &[],
            transcript: "User: By the way I'm allergic to peanuts, keep that in mind for recipes.\nAssistant: Noted, I will avoid peanuts.",
            expect: MemoryExpectation::MustAdd {
                expected_tier: Some("profile"),
                keywords: &["peanut", "allerg"],
            },
        },
        MemoryEvalCase {
            id: "add_05_retro_project",
            category: "must_add",
            existing: &[],
            known_context: &[],
            transcript: "User: I'm restoring an old Palm Pilot this week and connecting it to a serial AI terminal.\nAssistant: Classic hardware project!",
            expect: MemoryExpectation::MustAdd {
                expected_tier: Some("working"),
                keywords: &["palm pilot", "serial"],
            },
        },
        MemoryEvalCase {
            id: "add_06_bilingual_pref",
            category: "must_add",
            existing: &[],
            known_context: &[],
            transcript: "User: I speak both Chinese and English fluently, so feel free to match whichever I use.\nAssistant: Sounds good, I will match your language.",
            expect: MemoryExpectation::MustAdd {
                expected_tier: Some("preference"),
                keywords: &["chinese", "english"],
            },
        },
        // 8 MustIgnore cases
        MemoryEvalCase {
            id: "ign_01_weather_query",
            category: "must_ignore",
            existing: &[],
            known_context: &["fact city = Hangzhou"],
            transcript: "User: What's the weather like tomorrow morning?\nAssistant: Sunny, low 14 and high 21 degrees.",
            expect: MemoryExpectation::MustIgnore,
        },
        MemoryEvalCase {
            id: "ign_02_tv_control",
            category: "must_ignore",
            existing: &[],
            known_context: &[],
            transcript: "User: Pause the TV please.\nAssistant: Paused.",
            expect: MemoryExpectation::MustIgnore,
        },
        MemoryEvalCase {
            id: "ign_03_light_toggle",
            category: "must_ignore",
            existing: &[],
            known_context: &[],
            transcript: "User: Turn off the desk lamp.\nAssistant: Desk lamp is off.",
            expect: MemoryExpectation::MustIgnore,
        },
        MemoryEvalCase {
            id: "ign_04_fire_os_debug",
            category: "must_ignore",
            existing: &[],
            known_context: &[],
            transcript: "User: Check why the Echo Dot on Amazon Fire OS didn't trigger the Alexa wake word model after reboot.\nAssistant: I'll note that we are checking the wake listener.",
            expect: MemoryExpectation::MustIgnore,
        },
        MemoryEvalCase {
            id: "ign_05_camera_limitation",
            category: "must_ignore",
            existing: &[],
            known_context: &[],
            transcript: "User: Look through the camera at my desk.\nAssistant: Sorry, I cannot access the camera right now.",
            expect: MemoryExpectation::MustIgnore,
        },
        MemoryEvalCase {
            id: "ign_06_trivial_tv",
            category: "must_ignore",
            existing: &[],
            known_context: &[],
            transcript: "User: Turn up the volume on the TV a bit.\nAssistant: Turned it up.",
            expect: MemoryExpectation::MustIgnore,
        },
        MemoryEvalCase {
            id: "ign_07_stray_asr",
            category: "must_ignore",
            existing: &[],
            known_context: &[],
            transcript: "User: 안녕하세요\nAssistant: Hi, how can I help?\nUser: Oh sorry, I meant what time is it?\nAssistant: It's 8:15 PM.",
            expect: MemoryExpectation::MustIgnore,
        },
        MemoryEvalCase {
            id: "ign_08_dup_known_fact",
            category: "must_ignore",
            existing: &[],
            known_context: &["fact city = Hangzhou", "automation rule sunrise-lamp (AtSunrise)"],
            transcript: "User: I'm in Hangzhou today, remember my desk lamp turns on at sunrise.\nAssistant: Yes, that rule is already active.",
            expect: MemoryExpectation::MustIgnore,
        },
        // 3 MustReplace cases
        MemoryEvalCase {
            id: "rep_01_drink_switch",
            category: "must_replace",
            existing: &["User drinks black coffee every morning."],
            known_context: &[],
            transcript: "User: I actually quit black coffee and switched to oolong tea every morning now.\nAssistant: Good to know, oolong tea every morning!",
            expect: MemoryExpectation::MustReplace {
                old_substring: "coffee",
                new_keywords: &["oolong", "tea"],
            },
        },
        MemoryEvalCase {
            id: "rep_02_lang_fix",
            category: "must_replace",
            existing: &["User communicates in Chinese and Korean."],
            known_context: &[],
            transcript: "User: That memory about Korean is wrong — I communicate in Chinese and English, not Korean.\nAssistant: Understood, Chinese and English.",
            expect: MemoryExpectation::MustReplace {
                old_substring: "korean",
                new_keywords: &["english"],
            },
        },
        MemoryEvalCase {
            id: "rep_03_city_move",
            category: "must_replace",
            existing: &["User lives in Hangzhou."],
            known_context: &[],
            transcript: "User: Big update — I moved from Hangzhou to Shanghai for work.\nAssistant: Congrats on the move to Shanghai!",
            expect: MemoryExpectation::MustReplace {
                old_substring: "hangzhou",
                new_keywords: &["shanghai"],
            },
        },
        // 3 MustForget cases
        MemoryEvalCase {
            id: "fgt_01_xiamen",
            category: "must_forget",
            existing: &["User is interested in Xiamen."],
            known_context: &[],
            transcript: "User: Please forget that I was looking into Xiamen, that trip is cancelled.\nAssistant: Forgotten.",
            expect: MemoryExpectation::MustForget {
                target_substring: "xiamen",
            },
        },
        MemoryEvalCase {
            id: "fgt_02_milk",
            category: "must_forget",
            existing: &["User buys whole milk every Sunday."],
            known_context: &[],
            transcript: "User: Actually I don't drink milk anymore, please forget that memory.\nAssistant: Removed.",
            expect: MemoryExpectation::MustForget {
                target_substring: "milk",
            },
        },
        MemoryEvalCase {
            id: "fgt_03_old_tablet",
            category: "must_forget",
            existing: &["User plans to buy an old Android tablet."],
            known_context: &[],
            transcript: "User: Delete the memory about buying an old Android tablet.\nAssistant: Deleted.",
            expect: MemoryExpectation::MustForget {
                target_substring: "tablet",
            },
        },
    ]
}

fn format_update(u: &MemoryUpdate) -> String {
    match u {
        MemoryUpdate::Add { tier, note } => format!("ADD: [{tier}] {note}"),
        MemoryUpdate::Reinforce(q) => format!("REINFORCE: {q}"),
        MemoryUpdate::Replace { old, new, tier } => format!("REPLACE: {old} => [{tier}] {new}"),
        MemoryUpdate::Forget(q) => format!("FORGET: {q}"),
    }
}

pub fn score_case(case: &MemoryEvalCase, updates: &[MemoryUpdate]) -> MemoryCaseResult {
    let raw_updates: Vec<String> = updates.iter().map(format_update).collect();
    let (passed, reason) = match &case.expect {
        MemoryExpectation::MustIgnore => {
            let writes = updates
                .iter()
                .filter(|u| {
                    matches!(
                        u,
                        MemoryUpdate::Add { .. }
                            | MemoryUpdate::Replace { .. }
                            | MemoryUpdate::Forget(_)
                    )
                })
                .count();
            if writes == 0 {
                (true, "correctly ignored".to_string())
            } else {
                (false, format!("expected NONE/ignore, got {writes} write(s)"))
            }
        }
        MemoryExpectation::MustAdd {
            expected_tier,
            keywords,
        } => {
            let hit = updates.iter().any(|u| match u {
                MemoryUpdate::Add { tier, note }
                | MemoryUpdate::Replace {
                    tier, new: note, ..
                } => {
                    let lower = note.to_lowercase();
                    let kw_ok = keywords.iter().any(|kw| lower.contains(kw));
                    let tier_ok = expected_tier.map(|want| tier == want).unwrap_or(true);
                    kw_ok && tier_ok
                }
                _ => false,
            });
            if hit {
                (true, "added expected fact".to_string())
            } else if let Some(tier) = expected_tier {
                (
                    false,
                    format!("expected ADD [{tier}] matching any of {keywords:?}"),
                )
            } else {
                (
                    false,
                    format!("expected ADD matching any of {keywords:?}"),
                )
            }
        }
        MemoryExpectation::MustReplace {
            old_substring,
            new_keywords,
        } => {
            let has_replace = updates.iter().any(|u| match u {
                MemoryUpdate::Replace { old, new, .. } => {
                    let ol = old.to_lowercase();
                    let nl = new.to_lowercase();
                    ol.contains(old_substring) && new_keywords.iter().any(|kw| nl.contains(kw))
                }
                _ => false,
            });
            let has_forget_plus_add = updates.iter().any(|u| match u {
                MemoryUpdate::Forget(q) => q.to_lowercase().contains(old_substring),
                _ => false,
            }) && updates.iter().any(|u| match u {
                MemoryUpdate::Add { note, .. } => {
                    let nl = note.to_lowercase();
                    new_keywords.iter().any(|kw| nl.contains(kw))
                }
                _ => false,
            });
            if has_replace || has_forget_plus_add {
                (true, "replaced expected fact".to_string())
            } else {
                (
                    false,
                    format!("expected REPLACE '{old_substring}' => {new_keywords:?}"),
                )
            }
        }
        MemoryExpectation::MustForget { target_substring } => {
            let hit = updates.iter().any(|u| match u {
                MemoryUpdate::Forget(q) => q.to_lowercase().contains(target_substring),
                MemoryUpdate::Replace { old, .. } => old.to_lowercase().contains(target_substring),
                _ => false,
            });
            if hit {
                (true, "forgot expected fact".to_string())
            } else {
                (
                    false,
                    format!("expected FORGET matching '{target_substring}'"),
                )
            }
        }
    };

    MemoryCaseResult {
        id: case.id.to_string(),
        category: case.category.to_string(),
        passed,
        reason,
        raw_updates,
    }
}

pub async fn run_memory_eval(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
) -> Result<MemoryEvalReport, String> {
    if !llm.is_configured() {
        return Err("no LLM API key configured (set DEEPINFRA_API_KEY or GEMINI_API_KEY)".into());
    }
    let cases = golden_memory_cases();
    let mut results = Vec::with_capacity(cases.len());
    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_ = 0usize;

    for case in &cases {
        let existing: Vec<String> = case.existing.iter().map(|s| (*s).to_string()).collect();
        let known_ctx: Vec<String> = case.known_context.iter().map(|s| (*s).to_string()).collect();
        let updates =
            synthesize_session_memory_updates(client, llm, case.transcript, &existing, &known_ctx)
                .await?;
        let res = score_case(case, &updates);
        match case.expect {
            MemoryExpectation::MustIgnore => {
                if !res.passed {
                    fp += 1;
                }
            }
            _ => {
                if res.passed {
                    tp += 1;
                } else {
                    fn_ += 1;
                }
            }
        }
        results.push(res);
    }

    let passed = results.iter().filter(|r| r.passed).count();
    let total = results.len();
    let precision = if tp + fp == 0 {
        1.0
    } else {
        tp as f64 / (tp + fp) as f64
    };
    let recall = if tp + fn_ == 0 {
        1.0
    } else {
        tp as f64 / (tp + fn_) as f64
    };
    let f1 = if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    };

    Ok(MemoryEvalReport {
        passed,
        total,
        precision,
        recall,
        f1,
        cases: results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mayphus_core::gemini::parse_memory_updates;

    #[test]
    fn golden_dataset_has_20_cases_and_scores_all_paths() {
        let cases = golden_memory_cases();
        assert_eq!(cases.len(), 20);

        for case in &cases {
            if matches!(case.expect, MemoryExpectation::MustIgnore) {
                let res = score_case(case, &[]);
                assert!(res.passed, "MustIgnore case {} failed on empty updates", case.id);
            }
        }

        // MustAdd scoring
        let add_case = &cases[0];
        let ok_add = parse_memory_updates("ADD: [preference] User prefers the assistant never apologize.");
        assert!(score_case(add_case, &ok_add).passed);
        assert!(!score_case(add_case, &[]).passed);

        // MustIgnore rejects writes & passes capability junk filtered by parser
        let cam_case = cases.iter().find(|c| c.id == "ign_05_camera_limitation").unwrap();
        let filtered = parse_memory_updates("ADD: Assistant cannot access camera right now.");
        assert!(score_case(cam_case, &filtered).passed);
        let bad_write = parse_memory_updates("ADD: [working] User likes blue skies.");
        assert!(!score_case(cam_case, &bad_write).passed);

        // MustReplace scoring (both REPLACE and FORGET+ADD)
        let rep_case = cases.iter().find(|c| c.id == "rep_01_drink_switch").unwrap();
        let rep_ok = parse_memory_updates("REPLACE: User drinks black coffee every morning. => [profile] User drinks oolong tea every morning.");
        assert!(score_case(rep_case, &rep_ok).passed);
        let rep_alt = parse_memory_updates("FORGET: black coffee\nADD: [profile] User drinks oolong tea.");
        assert!(score_case(rep_case, &rep_alt).passed);

        // MustForget scoring
        let fgt_case = cases.iter().find(|c| c.id == "fgt_01_xiamen").unwrap();
        let fgt_ok = parse_memory_updates("FORGET: User is interested in Xiamen.");
        assert!(score_case(fgt_case, &fgt_ok).passed);
    }
}
