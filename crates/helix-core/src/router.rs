//! Fast zero-token command path, tool domain selector, and Gemini model tier router.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::HelixConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteDecision {
    pub tier: String, // "fast_path" | "execution" | "reasoning"
    pub model: String,
    pub effort: String,
    pub reason: String,
    pub domains: Vec<String>,
    pub fast_tool: String,
    pub fast_params: Value,
}

fn wake_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:(?:hey|ok|okay|yo|hi)[,\s]+)?(?:helix|jarvis)\b[\s,.!:;-]*")
            .expect("valid")
    })
}

fn trailing_noise_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\s.,;:!\-\u{2013}\u{2014}]+$").expect("valid"))
}

fn domain_patterns() -> &'static [(&'static str, Regex)] {
    static PATS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    PATS.get_or_init(|| {
        vec![
            ("mail_cal", Regex::new(r"(?i)\b(?:e-?mails?|gmail|inbox|draft|calendar|schedule|meeting|event|free time|class|deadline|brightspace|briefing|morning)\b").unwrap()),
            ("files", Regex::new(r"(?i)\b(?:files?|folders?|directory|path|desktop|downloads|documents|read|write|rename|move|copy|delete|undo|pdf)\b|[a-z]:\\").unwrap()),
            ("media_desktop", Regex::new(r"(?i)\b(?:music|spotify|apple music|song|track|play|pause|skip|volume|mute|window|app|launch|open|screenshot|screen|vitals|cpu|ram|battery|powershell|shell|terminal)\b").unwrap()),
            ("docs_office", Regex::new(r"(?i)\b(?:word|docx|powerpoint|pptx|slides?|deck|excel|xlsx|spreadsheet|paper|canon|ts4300)\b").unwrap()),
            ("workshop_3d", Regex::new(r"(?i)\b(?:3d|bambu|x1c|filament|nozzle|bed|stl|3mf|slice|slicer|onshape|cad|earcup|strut|print(?:er|ing)?)\b").unwrap()),
            ("code_git", Regex::new(r"(?i)\b(?:code|repo|git|github|pr|pull request|commit|branch|test|pytest|cargo|ruff|build|atrium|helix|jarvis|vscode|vs ?code|bug|refactor)\b").unwrap()),
            ("browser_chrome", Regex::new(r"(?i)\b(?:chrome|browser|tabs?|website|webpage|web ?app|landing page|portfolio|mockup|prototype|poster|graphic|design|ui|click|fill|form|scroll|navigate|screenshot|url|http|youtube|video|brightspace|canvas)\b").unwrap()),
            ("founder_ops", Regex::new(r"(?i)\b(?:stripe|payment|customer|subscription|revenue|cloudflare|dns|pages|deploy|analytics|parts|digikey|bom|shipment|tracking)\b").unwrap()),
            ("knowledge", Regex::new(r"(?i)\b(?:remember|memory|memories|forget|topic|note|knowledge|history|did i (?:say|tell)|archive|distill|inbox)\b").unwrap()),
            ("agents", Regex::new(r"(?i)\b(?:agents?|specialists?|orchestrate|delegate|swarm|team|architect|auditor|copywriter|marketer|designer|strategist|analyst|reviewer|security|qa|seo|growth|product manager|graphic design|visual design|brand identity|art direct(?:ion|or)?|poster|landing page|portfolio|typography|illustration|packaging|cover art|ui design|ux design|website design|aesthetic|redesign)\b|@[a-z][a-z0-9_-]{2,}").unwrap()),
            ("nodes", Regex::new(r"(?i)\b(?:mac|mac mini|laptop|phone|iphone|other computer|other machine|transfer|send me|imessage|text|my browser|my chrome|my screen|my tab|open tab|drive my browser|control my browser)\b").unwrap()),
        ]
    })
}

pub fn normalise(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let stripped = wake_re().replace(&flat, "");
    trailing_noise_re()
        .replace(&stripped, "")
        .trim()
        .to_string()
}

pub fn select_domains(text: &str) -> Vec<String> {
    let mut chosen = vec!["core".to_string(), "knowledge".to_string()];
    for (domain, re) in domain_patterns() {
        if !chosen.iter().any(|d| d == domain) && re.is_match(text) {
            chosen.push((*domain).to_string());
        }
    }
    chosen
}

fn match_fast_path(cleaned: &str) -> Option<(String, Value)> {
    static PATS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let pats = PATS.get_or_init(|| {
        vec![
            (
                Regex::new(r"(?i)^(?:printer|print)\s+status$").unwrap(),
                "printer.status",
            ),
            (Regex::new(r"(?i)^jobs$").unwrap(), "jobs.list"),
            (
                Regex::new(r"(?i)^(?:now playing|what'?s playing)\??$").unwrap(),
                "media.now_playing",
            ),
            (
                Regex::new(r"(?i)^(?:pause|pause (?:the )?music)$").unwrap(),
                "media.pause",
            ),
            (
                Regex::new(r"(?i)^(?:play|resume|unpause)(?: the music)?$").unwrap(),
                "media.play",
            ),
            (
                Regex::new(r"(?i)^(?:next|skip)(?: track| song)?$").unwrap(),
                "media.next",
            ),
            (
                Regex::new(r"(?i)^(?:previous|back)(?: track| song)?$").unwrap(),
                "media.previous",
            ),
            (Regex::new(r"(?i)^mute$").unwrap(), "media.volume"),
            (
                Regex::new(r"(?i)^(?:check my email|check email|inbox)$").unwrap(),
                "gmail.summary",
            ),
            (
                Regex::new(r"(?i)^(?:brief|briefing|morning brief(?:ing)?)$").unwrap(),
                "briefing.morning",
            ),
            (
                Regex::new(r"(?i)^(?:what'?s due|deadlines)\??$").unwrap(),
                "deadlines.upcoming",
            ),
        ]
    });
    static VOL_RE: OnceLock<Regex> = OnceLock::new();
    let vol =
        VOL_RE.get_or_init(|| Regex::new(r"(?i)^(?:set )?volume (?:to )?(\d{1,3})\s*%?$").unwrap());
    if let Some(caps) = vol.captures(cleaned)
        && let Ok(lvl) = caps[1].parse::<u32>()
    {
        return Some(("media.volume".into(), json!({ "level": lvl })));
    }
    for (re, tool) in pats {
        if re.is_match(cleaned) {
            let params = if *tool == "media.volume" {
                json!({ "mute": true })
            } else {
                json!({})
            };
            return Some(((*tool).to_string(), params));
        }
    }
    None
}

pub fn classify_tier(text: &str) -> (String, String) {
    let t = normalise(text);
    let n = t.split_whitespace().count();
    if n == 0 {
        return ("execution".into(), "empty request".into());
    }

    static ATTACH_RE: OnceLock<Regex> = OnceLock::new();
    static CMD_RE: OnceLock<Regex> = OnceLock::new();
    static TRIAGE_RE: OnceLock<Regex> = OnceLock::new();
    static GREET_RE: OnceLock<Regex> = OnceLock::new();
    static MEM_RE: OnceLock<Regex> = OnceLock::new();
    static CONF_RE: OnceLock<Regex> = OnceLock::new();
    static CODE_TOPIC_RE: OnceLock<Regex> = OnceLock::new();
    static CODE_WORK_RE: OnceLock<Regex> = OnceLock::new();
    static EXEC_WORK_RE: OnceLock<Regex> = OnceLock::new();
    static ORCH_RE: OnceLock<Regex> = OnceLock::new();
    static THINK_RE: OnceLock<Regex> = OnceLock::new();
    static DEEP_OPEN_RE: OnceLock<Regex> = OnceLock::new();
    static DEEP_ANY_RE: OnceLock<Regex> = OnceLock::new();
    static VOCAB_RE: OnceLock<Regex> = OnceLock::new();
    static HYPO_RE: OnceLock<Regex> = OnceLock::new();
    static BROKEN_RE: OnceLock<Regex> = OnceLock::new();
    static MATH_RE: OnceLock<Regex> = OnceLock::new();

    // Any turn carrying uploaded files, PDFs, or images always gets full Neon XHigh reasoning.
    if ATTACH_RE
        .get_or_init(|| {
            Regex::new(r"(?i)\[Attachment:|!\[[^\]]*\]\(/api/uploads/|/api/uploads/").unwrap()
        })
        .is_match(text)
    {
        return ("reasoning".into(), "attachment task".into());
    }

    // All real execution tasks and substantive work route to Neon XHigh.
    let is_exec_work = EXEC_WORK_RE
        .get_or_init(|| {
            Regex::new(r"(?i)\b(?:implement|build|create|make|write|draft|complete|finish|solve|generate|edit|modify|update|fix|hotfix(?:ed|ing)?|patch(?:ed|ing)?|refactor|rewrite|reword|shorten|simplify|redesign|restyle|polish|optimize|upgrade|repair|debug|diagnose|troubleshoot|deploy|ship|release|integrate|wire|configure|connect|set ?up|install|migrate|convert|export|summarize|analy[sz]e|audit|review|research|plan|design|model|slice|render|put together|work on|fill out|fill in|prepare|compile|run tests|study guide|drive my browser|control my browser|in my browser|click on|navigate to)\b").unwrap()
        })
        .is_match(&t);

    if n <= 3 && !is_exec_work {
        return ("execution".into(), "short request".into());
    }

    // Lightweight automated inbox check stays on Neon Medium so periodic triage is snappy.
    if TRIAGE_RE
        .get_or_init(|| Regex::new(r"(?i)^check unread emails\b").unwrap())
        .is_match(&t)
    {
        return ("execution".into(), "background inbox check".into());
    }

    if n <= 8
        && GREET_RE
            .get_or_init(|| Regex::new(r"(?i)^(?:hi|hello|hey|thanks|thank you|cheers|good (?:morning|afternoon|evening|night))\b").unwrap())
            .is_match(&t)
    {
        return ("execution".into(), "greeting".into());
    }

    if ORCH_RE
        .get_or_init(|| {
            Regex::new(r"(?i)@[a-z][a-z0-9_-]{2,}|\b(?:orchestrate|delegate|multi-?agent|specialist agents?|agency agents?|team of agents|use the .{2,35} agent)\b").unwrap()
        })
        .is_match(&t)
    {
        return ("reasoning".into(), "multi-agent orchestration".into());
    }

    // Always use reasoning tier (gemini-4-neon-xhigh) for coding, UI/web/graphic design,
    // Helix self-repair, debugging, and parametric 3D CAD engineering.
    let code_topic = CODE_TOPIC_RE
        .get_or_init(|| {
            Regex::new(r"(?i)\b(?:code|coding|codebase|repo|git|github|commit|branch|pull request|pr|bug|debug|refactor|compile|cargo|clippy|pytest|unittest|unit test|endpoint|api|backend|frontend|server|database|sqlite|sql|css|html|js|javascript|typescript|rust|python|shader|webgl|glsl|svg|canvas|ui|ux|layout|button|sidebar|modal|topbar|mobile view|web app|website|landing page|portfolio|dashboard|pwa|poster|flyer|banner|cover art|packaging|brand identity|brand book|graphic design|visual design|typography|color palette|illustration|artwork|pitch deck|slide deck|animation|micro-?interaction|aesthetic|helix|atrium|self-?repair|build123d|cad|3d model|enclosure|bracket|mount)\b|\b\w+\.(?:rs|py|js|ts|tsx|jsx|html|css|svg|toml|sql|sh)\b").unwrap()
        })
        .is_match(&t);
    let code_work = CODE_WORK_RE
        .get_or_init(|| {
            Regex::new(r"(?i)\b(?:fix|hotfix(?:ed|ing)?|patch(?:ed|ing)?|change|edit|modify|update|add|remove|delete|implement|build|create|make|craft|sketch|illustrate|animate|refactor|rewrite|optimize|improve|upgrade|redesign|restyle|polish|repair|debug|diagnose|troubleshoot|profile|benchmark|tweak|style|move|wire|integrate|deploy|ship|release|commit|push|tag|test|write|design|model|generate)\b").unwrap()
        })
        .is_match(&t);
    if code_topic && code_work {
        return ("reasoning".into(), "coding/design task".into());
    }

    if n <= 8
        && !is_exec_work
        && CONF_RE
            .get_or_init(|| Regex::new(r"(?i)^(?:yes|yeah|yep|yup|no|nope|nah|ok|okay|sure|fine|confirm(?:ed)?|cancel|stop|abort|go ahead|do it|go for it|proceed|approved?|never ?mind|sounds good)\b").unwrap())
            .is_match(&t)
    {
        return ("execution".into(), "confirmation".into());
    }
    if n <= 16
        && !is_exec_work
        && CMD_RE
            .get_or_init(|| Regex::new(r"(?i)^(?:status|jobs?|play|pause|resume|next|previous|skip|volume|mute|unmute|open|launch|focus|list|show|close|print|brief(?:ing)?|inbox|what time|what'?s playing|now playing)\b").unwrap())
            .is_match(&t)
    {
        return ("execution".into(), "quick command".into());
    }
    if n <= 18
        && !is_exec_work
        && MEM_RE
            .get_or_init(|| Regex::new(r"(?i)^(?:remember|note that|make a note|keep in mind|don'?t forget|forget|what did i (?:say|tell you|mention)|do you remember|remind me)\b").unwrap())
            .is_match(&t)
    {
        return ("execution".into(), "memory command".into());
    }

    if is_exec_work {
        return ("reasoning".into(), "execution work task".into());
    }

    let think_open = THINK_RE
        .get_or_init(|| Regex::new(r"(?i)^(?:design|architect|analy[sz]e|debug|diagnose|compare|evaluate|plan|research|investigate|review|assess|critique|rethink|reconsider|estimate|predict|prove|derive)\b").unwrap())
        .is_match(&t);
    let deep_open = DEEP_OPEN_RE
        .get_or_init(|| Regex::new(r"(?i)^(?:why|how come|how would|how should|should i|would it|what if|which is better|what(?:'s| is) the best way|is it worth|help me (?:understand|decide|think|figure out))\b").unwrap())
        .is_match(&t);
    let deep_any = DEEP_ANY_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:why|how come|how would|how should|should i|would it|what if|which is better|what(?:'s| is) the best way|is it worth|help me (?:understand|decide|think|figure out))\b").unwrap())
        .is_match(&t);
    let vocab = VOCAB_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:root cause|trade-?offs?|pros and cons|architecture|strategy|approach|reason about|think through|figure out|work out|explain(?: how| why)?|understand|implications?|risks?|worth it|whether|versus)\b").unwrap())
        .is_match(&t);
    let hypo = HYPO_RE
        .get_or_init(|| {
            Regex::new(r"(?i)\b(?:what if|suppose|imagine|hypothetically|in theory|assuming)\b")
                .unwrap()
        })
        .is_match(&t);
    let broken = BROKEN_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:keeps? (?:on )?(?:failing|crashing|breaking|dying|stalling|hanging)|(?:doesn'?t|does not|isn'?t|is not|won'?t) work(?:ing)?|not working|broken|crash(?:es|ed|ing)?|flaky|race condition|deadlock|feedback loop|memory leak|high cpu|(?:a lot|lots) of cpu|lag(?:ging|gy|s)?|static(?:y)?|stutter(?:ing)?|glitch(?:ing|y)?|freez(?:ing|es)|frozen|bug)\b").unwrap())
        .is_match(&t);
    let math = MATH_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:prove|proof|derive|derivation|theorem|lemma|integral|probability|expected value|converges?|asymptotic)\b").unwrap())
        .is_match(&t);

    if think_open || deep_open || deep_any || vocab || hypo || broken || math || n > 45 {
        let reason = if broken {
            "diagnosis"
        } else if math {
            "math/proof"
        } else if think_open || deep_open || deep_any {
            "deep reasoning"
        } else if vocab || hypo {
            "analysis"
        } else {
            "long prompt"
        };
        return ("reasoning".into(), reason.into());
    }

    // Everything else (quick questions, agenda checks, casual chat, simple file sends) uses Neon Medium.
    ("execution".into(), "lightweight chat".into())
}

#[derive(Clone)]
pub struct Router {
    config: Arc<HelixConfig>,
}

impl Router {
    pub fn new(config: Arc<HelixConfig>) -> Self {
        Self { config }
    }

    pub fn route(&self, text: &str, available_tools: Option<&BTreeSet<String>>) -> RouteDecision {
        let cleaned = normalise(text);
        if let Some((tool, params)) = match_fast_path(&cleaned)
            && available_tools.is_none_or(|set| set.contains(&tool))
        {
            return RouteDecision {
                tier: "fast_path".into(),
                model: String::new(),
                effort: "medium".into(),
                reason: format!("fast path ({tool})"),
                domains: vec!["core".into()],
                fast_tool: tool,
                fast_params: params,
            };
        }

        let domains = select_domains(&cleaned);
        let forced = self.config.router.force_tier.trim().to_lowercase();
        let (tier, reason) = if forced == "execution" || forced == "reasoning" {
            (forced, "forced by config".to_string())
        } else {
            classify_tier(text)
        };

        let (model, effort) = if tier == "reasoning" {
            (
                self.config.router.models.reasoning.clone(),
                "xhigh".to_string(),
            )
        } else {
            (
                self.config.router.models.execution.clone(),
                "medium".to_string(),
            )
        };

        RouteDecision {
            tier,
            model,
            effort,
            reason,
            domains,
            fast_tool: String::new(),
            fast_params: json!({}),
        }
    }
}
