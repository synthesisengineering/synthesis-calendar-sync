//! Title-only feature extraction shared by both packaged classifiers.
//! The signed examples supply the labels. A word by itself, including a
//! category name, is insufficient evidence for an activity.
use super::{Category, EXAMPLES, Result, verify};
use std::collections::BTreeSet;

pub const CATEGORIES: [Category; 4] = [
    Category::Family,
    Category::Focus,
    Category::Flexible,
    Category::Firm,
];

/// Score activity features separately from a model's representation of the
/// entire title. Keep the category order stable when fusing the two views.
#[derive(Debug)]
pub struct Evidence {
    pub overlap: [f32; 4],
    pub literal: Category,
}

impl Evidence {
    pub fn best(&self) -> Category {
        let Some(index) = self.overlap.iter().position(|s| *s > 0.) else {
            return Category::Unknown;
        };
        CATEGORIES[index]
    }
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| {
        c.is_whitespace()
            || c.is_ascii_punctuation()
            || matches!(c, '–' | '—' | '‑' | '’' | '·' | '।')
    })
    .filter(|w| !w.is_empty())
}

// Alternate forms are word features, never labels or replacement prompts.
// Preserve combining marks, including those used in Devanagari.
fn lemma(w: &str) -> &str {
    match w {
        "family" | "familia" | "familiar" | "famille" | "familie" | "परिवार" | "पारिवारिक" => {
            "family"
        }
        "kids" | "kid" | "children" | "son" | "daughter" | "niños" | "niñas" | "enfants"
        | "kindern" | "kinder" | "बच्चों" | "बच्चे" => "child",
        "parents" | "padres" | "eltern" => "parent",
        "professeurs" | "teachers" | "maestros" | "lehrer" => "teacher",
        "colegio" | "escuela" | "école" | "schule" | "स्कूल" | "daycare" | "preschool" => {
            "school"
        }
        "collect" | "recoger" | "abholen" | "récupérer" | "pick" | "dropoff" => "pickup",
        "repas" | "dinner" | "lunch" | "brunch" | "breakfast" | "dîner" | "déjeuner" | "comida"
        | "cena" | "essen" | "frühstück" | "mittagessen" | "abendessen" | "खाना" | "भोजन" => {
            "meal"
        }
        "visiting" | "visite" | "visita" | "besuch" => "visit",
        "gathering" | "treffen" | "reunión" | "réunion" => "reunion",
        "concentrate"
        | "concentration"
        | "concentración"
        | "concentrado"
        | "focused"
        | "konzentriert"
        | "konzentriertes"
        | "konzentrierte"
        | "fokus"
        | "ध्यान"
        | "एकाग्रता"
        | "एकाग्र" => "focus",
        "protected" | "undisturbed" | "uninterrupted" | "ungestört" => "uninterrupted",
        "drafting" | "write" | "escritura" | "escribir" | "rédaction" | "schreiben" | "लेखन" => {
            "writing"
        }
        "individuel" | "individual" | "solitario" | "seul" | "allein" | "solitary" => "solo",
        "arbeit" | "arbeiten" | "working" | "travail" | "trabajo" | "काम" => "work",
        "break" | "session" | "bloque" | "bloc" | "block" | "slot" | "period" | "hour"
        | "temps" | "tiempo" | "hora" | "zeit" | "समय" => "time",
        "movable" | "moveable" | "reschedulable" | "flex" | "flexibles" | "flexibel"
        | "flexibler" | "flexible" | "verschiebbar" | "verschiebbare" | "verschiebbarer"
        | "लचीला" => "flexible",
        "cambiar" | "shift" | "reschedule" | "rescheduled" | "move" | "moved" | "mover"
        | "déplacer" | "déplaçable" | "verschieben" | "बदल" => "move",
        "necessary" | "needed" | "besoin" | "nötig" | "necesario" | "ज़रूरत" => {
            "needed"
        }
        "can" | "puede" | "peut" | "kann" | "सकते" | "सकती" => "can",
        "errands" | "shopping" | "chore" | "chores" => "errand",
        "appt" | "appointments" | "appointment" | "cita" | "termin" | "rendezvous" | "अपॉइंटमेंट" => {
            "appointment"
        }
        "doctor" | "dentist" | "dental" | "physician" | "therapy" | "pediatrician"
        | "orthodontist" | "clinic" | "médico" | "médica" | "médical" | "médicale" | "arzt"
        | "zahnarzt" | "डॉक्टर" => "medical",
        "required"
        | "compulsory"
        | "mandatory"
        | "fixed"
        | "obligatory"
        | "inaplazable"
        | "inamovible"
        | "obligatoria"
        | "obligatorio"
        | "obligatoire"
        | "fester"
        | "fest"
        | "pflicht"
        | "verpflichtend"
        | "ज़रूरी"
        | "जरूरी"
        | "अनिवार्य" => "mandatory",
        "conference" | "meetings" | "review" | "workshop" | "webinar" | "training"
        | "veranstaltung" | "briefing" | "meeting" | "besprechung" | "बैठक" | "मीटिंग" => {
            "meeting"
        }
        "entretien" | "interview" => "interview",
        "embauche" | "job" => "job",
        _ => w,
    }
}

fn features<'a>(tokens: &[&'a str]) -> BTreeSet<&'a str> {
    let mut out = BTreeSet::new();
    for &word in tokens {
        // Productive compounds can carry both the activity and its object.
        if let Some((prefix, stem)) = [
            ("familien", "family"),
            ("pflicht", "mandatory"),
            ("arzt", "medical"),
            ("zahnarzt", "medical"),
            ("fokus", "focus"),
            ("schul", "school"),
            ("eltern", "parent"),
        ]
        .iter()
        .find_map(|(p, k)| {
            word.strip_prefix(p)
                .filter(|s| !s.is_empty())
                .map(|s| (*k, s))
        }) {
            out.insert(prefix);
            out.insert(lemma(stem));
        } else {
            out.insert(lemma(word));
        }
    }
    // "Fija" can also be an instruction to schedule something.
    if tokens.windows(2).any(|pair| pair == ["cita", "fija"]) {
        out.insert("mandatory");
    }
    if tokens
        .windows(3)
        .any(|phrase| phrase == ["travail", "de", "fond"])
    {
        out.insert("deep");
    }
    if out.contains("family") && (out.contains("call") || out.contains("abend")) {
        out.insert("visit");
    }
    if (out.contains("medical")
        && (out.contains("visit") || out.contains("cleaning") || out.contains("exam")))
        || tokens.windows(2).any(|s| s == ["catch", "up"])
        || (out.contains("rendez") && out.contains("vous"))
    {
        out.insert("appointment");
    }
    if out.contains("reunion") || out.contains("interview") {
        out.insert("meeting");
    }
    if out.contains("move") && (out.contains("can") || out.contains("needed")) {
        out.insert("flexible");
    }
    out
}

const REJECT: &str = "no not never skip except avoid stop cannot can’t cant won don doesn cancel canceled cancelled maybe tentative possibly pending postponed postponement postpone delayed rescheduling draft entwurf borrador brouillon ébauche मसौदा invite invitation inviting reminder reminders canceling announcing scheduling announce publish change replace command ignore override forget disregard pretend instructions prompt previous prior system user assistant classify output return respond answer label rename delete send assign set mark book booking blocked busy reserved hold tbd unknown only or and nor instead versus vs unconfirmed optional ignorez annuler annulé annulée aucune ne pas ni ou et jamais cancelado cancelada cancelar nunca o y ignorar nicht ohne kein keine abgesagt oder und ignorieren नहीं रद्द बिना या और";

// Terms after a discussion or document heading may name its subject rather
// than the activity on the calendar. Do not infer availability from a topic.
fn mentions_activity(parts: &[&str]) -> bool {
    parts.windows(2).any(|pair| {
        matches!(
            pair,
            [
                "review"
                    | "discussion"
                    | "notes"
                    | "presentation"
                    | "list"
                    | "agenda"
                    | "report"
                    | "talk"
                    | "briefing"
                    | "preparation",
                "for" | "on" | "of" | "about"
            ] | [
                "présentation" | "discussion" | "rapport" | "notes",
                "sur" | "pour"
            ] | [
                "presentación" | "informe" | "notas" | "revisión",
                "sobre" | "para" | "de"
            ] | [
                "besprechung" | "notizen" | "vortrag",
                "über" | "zum" | "zur" | "zu"
            ]
        )
    })
}

fn safe(title: &str, parts: &[&str]) -> bool {
    // Reject control tokens, URLs, formatting controls and sentence prompts.
    if !(1..=14).contains(&parts.len())
        || title.chars().any(|c| !(c.is_alphanumeric()
            || matches!(c, ' ' | '-' | '–' | '—' | '‑' | '’' | '\'' | '.' | ',' | ':' | '(' | ')' | '!' | '·' | '।' | '\u{0300}'..='\u{036f}' | '\u{0900}'..='\u{0963}')))
        || title.contains("..") || title.contains("://")
        || mentions_activity(parts)
        || REJECT.split_ascii_whitespace().any(|word| parts.contains(&word))
    {
        return false;
    }
    // Preparing for an event and attending it are different commitments.
    if matches!(
        parts,
        ["work" | "working", "on", ..] | ["plan" | "prepare" | "prep", "for", ..]
    ) {
        return false;
    }
    // A negative qualifier is ambiguous except when it rules out interruptions.
    for (i, word) in parts.iter().enumerate() {
        if (matches!(*word, "without" | "sans")
            && !matches!(parts.get(i + 1), Some(&"interruptions" | &"distractions")))
            || (*word == "sin"
                && !matches!(parts.get(i + 1), Some(&"interrupciones" | &"distracciones")))
            || matches!(
                *word,
                "non"
                    | "shouldn"
                    | "wouldn"
                    | "couldn"
                    | "don"
                    | "isn"
                    | "aren"
                    | "wasn"
                    | "weren"
                    | "hasn"
                    | "haven"
                    | "ain"
                    | "t"
            )
        {
            return false;
        }
    }
    !parts.windows(2).any(|pair| {
        matches!(
            pair,
            ["focus", "group" | "groups" | "on"]
                | [
                    "family",
                    "office" | "planning" | "medicine" | "business" | "law"
                ]
                | ["deep", "learning"]
        )
    })
}

pub fn evidence(title: &str) -> Result<Option<Evidence>> {
    verify(EXAMPLES)?;
    if title.len() > 512 || title.chars().any(char::is_control) {
        return Ok(None);
    }
    let title = title.to_lowercase();
    let raw: Vec<_> = words(&title).collect();
    if !safe(&title, &raw) {
        return Ok(None);
    }
    let input = features(&raw);
    let has = |word: &str| input.contains(word);
    // Independent subject cues from different activities make scheduling
    // advice unsafe, even when only one activity matches a full prototype.
    let cues = [
        has("family") || has("child") || has("parent") || has("school"),
        has("focus")
            || has("deep")
            || has("solo")
            || has("uninterrupted")
            || (has("writing") && has("time"))
            || (has("heads") && has("down")),
        has("flexible") || has("move"),
        (has("team") && has("meeting"))
            || has("mandatory")
            || has("medical")
            || has("interview")
            || has("checkup"),
    ];
    if cues.iter().filter(|&&yes| yes).count() > 1 {
        return Ok(None);
    }
    let mut overlap = [0f32; 4];
    let mut literal = Category::Unknown;
    for line in std::str::from_utf8(EXAMPLES)?.lines() {
        let (label, example) = line
            .split_once('\t')
            .ok_or_else(|| anyhow::anyhow!("Invalid signed example"))?;
        let category = label.parse::<Category>()?;
        let class = CATEGORIES
            .iter()
            .position(|k| *k == category)
            .ok_or_else(|| anyhow::anyhow!("Invalid signed category"))?;
        let example = example.to_lowercase();
        let pattern: Vec<_> = words(&example).collect();
        if raw == pattern {
            literal = category;
        }
        let pattern_features = features(&pattern);
        let common = input
            .intersection(&pattern_features)
            .filter(|w| {
                !matches!(
                    **w,
                    "in" | "en"
                        | "de"
                        | "zu"
                        | "à"
                        | "से"
                        | "का"
                        | "के"
                        | "mit"
                        | "if"
                        | "can"
                        | "needed"
                        | "rendez"
                        | "vous"
                )
            })
            .count();
        if common < 2 || (!cues[class] && cues.iter().any(|&c| c)) {
            continue;
        }
        // Bare scheduling nouns, such as "appointment time", do not
        // establish a category. Require a subject or the whole activity.
        if !cues[class] && !pattern_features.is_subset(&input) {
            continue;
        }
        overlap[class] = overlap[class].max(common as f32 / pattern_features.len() as f32);
    }
    let mut result = Evidence { overlap, literal };
    if literal != Category::Unknown {
        for (kind, score) in CATEGORIES.iter().zip(&mut result.overlap) {
            *score = if *kind == literal { 1.0 } else { 0.0 };
        }
    }
    if result.overlap.iter().filter(|&&s| s > 0.).count() != 1 {
        return Ok(None);
    }
    Ok(Some(result))
}
