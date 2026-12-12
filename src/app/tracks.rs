//! A video's audio and subtitle tracks, as every player shows them: their labels
//! ("English · Dolby Digital Plus 5.1", "French (Forced)") and the tracks to play
//! first, from the title's original language and the viewer's.
//!
//! What a player engine says of a track (libmpv's `track-list`, Media3's formats...)
//! becomes [`TrackDetails`], which [`tracks`] turns into [`Track`]s. The app keeps the
//! engine's ids and selects through the engine.
//!
//! The first choice ([`choose_audio`], [`choose_subtitle`]):
//! - the audio in the title's original language (the file's default when unknown),
//!   else in the viewer's language, else the file's default;
//! - with the audio in the viewer's language, only its forced subtitles; otherwise
//!   full subtitles (not forced, SDH only without others) in the viewer's language,
//!   else in the original language.
//!
//! A pick in the player's menus ([`TrackChoice`]) wins in the next videos: the
//! closest track in its language, and subtitles turned off stay off.

/// What a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Audio,
    Subtitle,
}

/// What a player engine says of a track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackDetails {
    /// Its name in the file ("Commentary", "VFQ").
    pub title: Option<String>,
    /// An ISO 639-1 or 639-2 code, maybe with a region ("en-US").
    pub language: Option<String>,
    /// The codec's name ("eac3", libmpv) or MIME type ("audio/eac3-joc", Media3).
    pub codec: Option<String>,
    pub channels: Option<u32>,
    /// The file marks it as the one to play.
    pub default: bool,
    /// Subtitles: forced. `None` when the engine cannot say: the title then tells.
    pub forced: Option<bool>,
    /// Subtitles: for the deaf and hard of hearing. `None` when the engine cannot
    /// say: the title then tells.
    pub hearing_impaired: Option<bool>,
    /// Subtitles: from a file of its own, not the video's.
    pub external: bool,
}

/// An audio or subtitle track, named for the player's menus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub kind: TrackKind,
    /// The engine's id of the track.
    pub id: String,
    /// "English · Dolby Digital Plus 5.1", "French · VFQ · Dolby Digital 5.1",
    /// "French (Forced)", "Audio 2".
    pub label: String,
    /// ISO 639-1 code when known ("fre", "fr-FR": "fr"), empty without a language.
    pub language: String,
    /// The file marks it as the one to play.
    pub default: bool,
    /// Subtitles of only what the audio's language does not say (signs, foreign
    /// lines).
    pub forced: bool,
    /// Subtitles for the deaf and hard of hearing (SDH, CC).
    pub hearing_impaired: bool,
}

impl Track {
    /// A track from what the engine says of it. `index` is its position among the
    /// tracks of its kind, from 0: it numbers a track with neither a language nor a
    /// title ("Audio 2").
    pub fn new(
        kind: TrackKind,
        id: impl Into<String>,
        details: &TrackDetails,
        index: usize,
    ) -> Self {
        let subtitle = kind == TrackKind::Subtitle;
        Track {
            kind,
            id: id.into(),
            label: track_label(kind, details, index),
            language: normalize_language(details.language.as_deref().unwrap_or_default()),
            default: details.default,
            forced: subtitle && is_forced(details),
            hearing_impaired: subtitle && is_hearing_impaired(details),
        }
    }
}

/// The tracks of a video, in the engine's order: each numbered among its kind, and
/// two of a kind named alike told apart by their number ("English · Track 2").
pub fn tracks(details: impl IntoIterator<Item = (TrackKind, String, TrackDetails)>) -> Vec<Track> {
    let mut counts = [0usize; 2];
    let mut tracks: Vec<(usize, Track)> = details
        .into_iter()
        .map(|(kind, id, details)| {
            let index = &mut counts[kind as usize];
            let track = Track::new(kind, id, &details, *index);
            *index += 1;
            (*index, track)
        })
        .collect();
    let labels: Vec<(TrackKind, String)> = tracks
        .iter()
        .map(|(_, track)| (track.kind, track.label.clone()))
        .collect();
    for (number, track) in &mut tracks {
        let same = labels
            .iter()
            .filter(|(kind, label)| *kind == track.kind && *label == track.label)
            .count();
        if same > 1 {
            track.label = format!("{} · Track {number}", track.label);
        }
    }
    tracks.into_iter().map(|(_, track)| track).collect()
}

// Languages.

/// Codes that name no language: undetermined, multiple, none.
const NO_LANGUAGE: &[&str] = &["", "und", "unk", "mis", "mul", "zxx", "qaa"];

/// The ISO 639-1 languages (and Filipino, which has only a 639-2 code): the code the
/// tracks keep, the ISO 639-2 terminology and bibliographic codes (empty when the
/// same), the English name.
const LANGUAGES: &[(&str, &str, &str, &str)] = &[
    ("aa", "aar", "", "Afar"),
    ("ab", "abk", "", "Abkhazian"),
    ("ae", "ave", "", "Avestan"),
    ("af", "afr", "", "Afrikaans"),
    ("ak", "aka", "", "Akan"),
    ("am", "amh", "", "Amharic"),
    ("an", "arg", "", "Aragonese"),
    ("ar", "ara", "", "Arabic"),
    ("as", "asm", "", "Assamese"),
    ("av", "ava", "", "Avaric"),
    ("ay", "aym", "", "Aymara"),
    ("az", "aze", "", "Azerbaijani"),
    ("ba", "bak", "", "Bashkir"),
    ("be", "bel", "", "Belarusian"),
    ("bg", "bul", "", "Bulgarian"),
    ("bh", "bih", "", "Bihari"),
    ("bi", "bis", "", "Bislama"),
    ("bm", "bam", "", "Bambara"),
    ("bn", "ben", "", "Bengali"),
    ("bo", "bod", "tib", "Tibetan"),
    ("br", "bre", "", "Breton"),
    ("bs", "bos", "", "Bosnian"),
    ("ca", "cat", "", "Catalan"),
    ("ce", "che", "", "Chechen"),
    ("ch", "cha", "", "Chamorro"),
    ("co", "cos", "", "Corsican"),
    ("cr", "cre", "", "Cree"),
    ("cs", "ces", "cze", "Czech"),
    ("cu", "chu", "", "Church Slavic"),
    ("cv", "chv", "", "Chuvash"),
    ("cy", "cym", "wel", "Welsh"),
    ("da", "dan", "", "Danish"),
    ("de", "deu", "ger", "German"),
    ("dv", "div", "", "Divehi"),
    ("dz", "dzo", "", "Dzongkha"),
    ("ee", "ewe", "", "Ewe"),
    ("el", "ell", "gre", "Greek"),
    ("en", "eng", "", "English"),
    ("eo", "epo", "", "Esperanto"),
    ("es", "spa", "", "Spanish"),
    ("et", "est", "", "Estonian"),
    ("eu", "eus", "baq", "Basque"),
    ("fa", "fas", "per", "Persian"),
    ("ff", "ful", "", "Fulah"),
    ("fi", "fin", "", "Finnish"),
    ("fj", "fij", "", "Fijian"),
    ("fo", "fao", "", "Faroese"),
    ("fr", "fra", "fre", "French"),
    ("fy", "fry", "", "Western Frisian"),
    ("ga", "gle", "", "Irish"),
    ("gd", "gla", "", "Scottish Gaelic"),
    ("gl", "glg", "", "Galician"),
    ("gn", "grn", "", "Guarani"),
    ("gu", "guj", "", "Gujarati"),
    ("gv", "glv", "", "Manx"),
    ("ha", "hau", "", "Hausa"),
    ("he", "heb", "", "Hebrew"),
    ("hi", "hin", "", "Hindi"),
    ("ho", "hmo", "", "Hiri Motu"),
    ("hr", "hrv", "", "Croatian"),
    ("ht", "hat", "", "Haitian Creole"),
    ("hu", "hun", "", "Hungarian"),
    ("hy", "hye", "arm", "Armenian"),
    ("hz", "her", "", "Herero"),
    ("ia", "ina", "", "Interlingua"),
    ("id", "ind", "", "Indonesian"),
    ("ie", "ile", "", "Interlingue"),
    ("ig", "ibo", "", "Igbo"),
    ("ii", "iii", "", "Sichuan Yi"),
    ("ik", "ipk", "", "Inupiaq"),
    ("io", "ido", "", "Ido"),
    ("is", "isl", "ice", "Icelandic"),
    ("it", "ita", "", "Italian"),
    ("iu", "iku", "", "Inuktitut"),
    ("ja", "jpn", "", "Japanese"),
    ("jv", "jav", "", "Javanese"),
    ("ka", "kat", "geo", "Georgian"),
    ("kg", "kon", "", "Kongo"),
    ("ki", "kik", "", "Kikuyu"),
    ("kj", "kua", "", "Kuanyama"),
    ("kk", "kaz", "", "Kazakh"),
    ("kl", "kal", "", "Kalaallisut"),
    ("km", "khm", "", "Khmer"),
    ("kn", "kan", "", "Kannada"),
    ("ko", "kor", "", "Korean"),
    ("kr", "kau", "", "Kanuri"),
    ("ks", "kas", "", "Kashmiri"),
    ("ku", "kur", "", "Kurdish"),
    ("kv", "kom", "", "Komi"),
    ("kw", "cor", "", "Cornish"),
    ("ky", "kir", "", "Kyrgyz"),
    ("la", "lat", "", "Latin"),
    ("lb", "ltz", "", "Luxembourgish"),
    ("lg", "lug", "", "Ganda"),
    ("li", "lim", "", "Limburgish"),
    ("ln", "lin", "", "Lingala"),
    ("lo", "lao", "", "Lao"),
    ("lt", "lit", "", "Lithuanian"),
    ("lu", "lub", "", "Luba-Katanga"),
    ("lv", "lav", "", "Latvian"),
    ("mg", "mlg", "", "Malagasy"),
    ("mh", "mah", "", "Marshallese"),
    ("mi", "mri", "mao", "Maori"),
    ("mk", "mkd", "mac", "Macedonian"),
    ("ml", "mal", "", "Malayalam"),
    ("mn", "mon", "", "Mongolian"),
    ("mr", "mar", "", "Marathi"),
    ("ms", "msa", "may", "Malay"),
    ("mt", "mlt", "", "Maltese"),
    ("my", "mya", "bur", "Burmese"),
    ("na", "nau", "", "Nauru"),
    ("nb", "nob", "", "Norwegian Bokmål"),
    ("nd", "nde", "", "North Ndebele"),
    ("ne", "nep", "", "Nepali"),
    ("ng", "ndo", "", "Ndonga"),
    ("nl", "nld", "dut", "Dutch"),
    ("nn", "nno", "", "Norwegian Nynorsk"),
    ("no", "nor", "", "Norwegian"),
    ("nr", "nbl", "", "South Ndebele"),
    ("nv", "nav", "", "Navajo"),
    ("ny", "nya", "", "Chichewa"),
    ("oc", "oci", "", "Occitan"),
    ("oj", "oji", "", "Ojibwa"),
    ("om", "orm", "", "Oromo"),
    ("or", "ori", "", "Odia"),
    ("os", "oss", "", "Ossetian"),
    ("pa", "pan", "", "Punjabi"),
    ("pi", "pli", "", "Pali"),
    ("pl", "pol", "", "Polish"),
    ("ps", "pus", "", "Pashto"),
    ("pt", "por", "", "Portuguese"),
    ("qu", "que", "", "Quechua"),
    ("rm", "roh", "", "Romansh"),
    ("rn", "run", "", "Rundi"),
    ("ro", "ron", "rum", "Romanian"),
    ("ru", "rus", "", "Russian"),
    ("rw", "kin", "", "Kinyarwanda"),
    ("sa", "san", "", "Sanskrit"),
    ("sc", "srd", "", "Sardinian"),
    ("sd", "snd", "", "Sindhi"),
    ("se", "sme", "", "Northern Sami"),
    ("sg", "sag", "", "Sango"),
    ("si", "sin", "", "Sinhala"),
    ("sk", "slk", "slo", "Slovak"),
    ("sl", "slv", "", "Slovenian"),
    ("sm", "smo", "", "Samoan"),
    ("sn", "sna", "", "Shona"),
    ("so", "som", "", "Somali"),
    ("sq", "sqi", "alb", "Albanian"),
    ("sr", "srp", "", "Serbian"),
    ("ss", "ssw", "", "Swati"),
    ("st", "sot", "", "Southern Sotho"),
    ("su", "sun", "", "Sundanese"),
    ("sv", "swe", "", "Swedish"),
    ("sw", "swa", "", "Swahili"),
    ("ta", "tam", "", "Tamil"),
    ("te", "tel", "", "Telugu"),
    ("tg", "tgk", "", "Tajik"),
    ("th", "tha", "", "Thai"),
    ("ti", "tir", "", "Tigrinya"),
    ("tk", "tuk", "", "Turkmen"),
    ("tl", "tgl", "", "Tagalog"),
    ("tn", "tsn", "", "Tswana"),
    ("to", "ton", "", "Tongan"),
    ("tr", "tur", "", "Turkish"),
    ("ts", "tso", "", "Tsonga"),
    ("tt", "tat", "", "Tatar"),
    ("tw", "twi", "", "Twi"),
    ("ty", "tah", "", "Tahitian"),
    ("ug", "uig", "", "Uyghur"),
    ("uk", "ukr", "", "Ukrainian"),
    ("ur", "urd", "", "Urdu"),
    ("uz", "uzb", "", "Uzbek"),
    ("ve", "ven", "", "Venda"),
    ("vi", "vie", "", "Vietnamese"),
    ("vo", "vol", "", "Volapük"),
    ("wa", "wln", "", "Walloon"),
    ("wo", "wol", "", "Wolof"),
    ("xh", "xho", "", "Xhosa"),
    ("yi", "yid", "", "Yiddish"),
    ("yo", "yor", "", "Yoruba"),
    ("za", "zha", "", "Zhuang"),
    ("zh", "zho", "chi", "Chinese"),
    ("zu", "zul", "", "Zulu"),
    ("fil", "fil", "", "Filipino"),
];

/// A language a viewer can pick, for a language setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
    /// ISO 639-1 code.
    pub code: String,
    /// Its English name.
    pub name: String,
}

/// The languages with a name, by name.
pub fn known_languages() -> Vec<Language> {
    let mut languages: Vec<Language> = LANGUAGES
        .iter()
        .map(|(code, _, _, name)| Language {
            code: (*code).to_owned(),
            name: (*name).to_owned(),
        })
        .collect();
    languages.sort_by(|a, b| a.name.cmp(&b.name));
    languages
}

/// The ISO 639-1 code of a language code when known ("fre", "fr-FR", "pt_BR": "fr",
/// "pt"), the code otherwise, empty for no or an undetermined language.
pub fn normalize_language(code: &str) -> String {
    let base = code
        .trim()
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if NO_LANGUAGE.contains(&base.as_str()) {
        return String::new();
    }
    if base.len() != 3 {
        return base;
    }
    LANGUAGES
        .iter()
        .find(|(_, terminology, bibliographic, _)| *terminology == base || *bibliographic == base)
        .map_or(base, |(code, ..)| (*code).to_owned())
}

/// Both codes name the same language.
pub fn same_language(a: &str, b: &str) -> bool {
    let a = normalize_language(a);
    !a.is_empty() && a == normalize_language(b)
}

/// A language's English name; for an unknown code, the code (in capitals when it
/// has 3 letters or fewer); `None` without a language.
pub fn language_name(code: &str) -> Option<String> {
    let normalized = normalize_language(code);
    if normalized.is_empty() {
        return None;
    }
    if let Some((.., name)) = LANGUAGES.iter().find(|(code, ..)| *code == normalized) {
        return Some((*name).to_owned());
    }
    let raw = code.trim();
    Some(if raw.chars().count() <= 3 {
        raw.to_uppercase()
    } else {
        raw.to_owned()
    })
}

/// The viewer's language: the one set in the app's settings, else the system's;
/// `None` when neither is known.
pub fn preferred_language(setting: Option<&str>, system: Option<&str>) -> Option<String> {
    [setting, system]
        .into_iter()
        .flatten()
        .map(normalize_language)
        .find(|language| !language.is_empty())
}

// Labels.

/// "Forced" in English, French, Spanish, Italian, Portuguese and German.
const FORCED_WORDS: &[&str] = &[
    "forced",
    "force",
    "forces",
    "forcé",
    "forcés",
    "forcee",
    "forcees",
    "forcée",
    "forcées",
    "forzado",
    "forzada",
    "forzados",
    "forzadas",
    "forzati",
    "forzate",
    "forcado",
    "forcada",
    "forcados",
    "forcadas",
    "forçado",
    "forçada",
    "forçados",
    "forçadas",
    "erzwungen",
];

/// The title's words, lowercase: letters (accented ones too) and digits.
fn words(title: &str) -> impl Iterator<Item = String> + '_ {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

fn says_forced(title: &str) -> bool {
    words(title).any(|word| FORCED_WORDS.contains(&word.as_str()))
}

fn says_hearing_impaired(title: &str) -> bool {
    let words: Vec<String> = words(title).collect();
    words.iter().any(|word| word == "sdh" || word == "cc")
        || words
            .windows(2)
            .any(|pair| pair[0] == "hearing" && pair[1] == "impaired")
}

fn is_forced(details: &TrackDetails) -> bool {
    details
        .forced
        .unwrap_or_else(|| says_forced(details.title.as_deref().unwrap_or_default()))
}

fn is_hearing_impaired(details: &TrackDetails) -> bool {
    details
        .hearing_impaired
        .unwrap_or_else(|| says_hearing_impaired(details.title.as_deref().unwrap_or_default()))
}

/// The file's title, unless it only says the language, Forced or SDH, which the
/// label says on its own.
fn informative_title<'a>(details: &'a TrackDetails, language: Option<&str>) -> Option<&'a str> {
    let title = details
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())?;
    let flags = ["sdh", "cc", "hearing", "impaired"];
    let rest: Vec<String> = words(title)
        .filter(|word| !FORCED_WORDS.contains(&word.as_str()) && !flags.contains(&word.as_str()))
        .collect();
    let rest = rest.join(" ");
    let is_language = |name: Option<&str>| name.is_some_and(|name| rest.eq_ignore_ascii_case(name));
    if rest.is_empty() || is_language(language) || is_language(details.language.as_deref()) {
        return None;
    }
    Some(title)
}

/// A codec's name: Dolby's and DTS' names for theirs, else short names.
pub(super) fn codec_name(codec: &str) -> Option<String> {
    let codec = codec.trim().to_ascii_lowercase();
    let codec = codec.strip_prefix("audio/").unwrap_or(&codec);
    let codec = (codec.strip_prefix("x-"))
        .or_else(|| codec.strip_prefix("vnd."))
        .unwrap_or(codec);
    let name = match codec {
        "" => return None,
        "ac3" => "Dolby Digital",
        "eac3" => "Dolby Digital Plus",
        "eac3-joc" => "Dolby Digital Plus Atmos",
        "truehd" | "true-hd" | "mlp" => "Dolby TrueHD",
        "dts" => "DTS",
        "dts.hd" => "DTS-HD",
        "dts.uhd" => "DTS:X",
        "aac" | "mp4a-latm" => "AAC",
        "flac" => "FLAC",
        "opus" => "Opus",
        "mp3" | "mpeg" => "MP3",
        "vorbis" => "Vorbis",
        "raw" => "PCM",
        other if other.starts_with("pcm") => "PCM",
        other => return Some(other.to_uppercase()),
    };
    Some(name.to_owned())
}

/// An audio track's format, as its label ends: codec and channel layout ("Dolby
/// Digital Plus 5.1", "AAC Stereo"); `None` when neither is known. For a row that
/// shows the format alone (a player's info), so it reads like the track menus.
pub fn audio_format(codec: Option<&str>, channels: Option<u32>) -> Option<String> {
    let parts: Vec<String> = [codec.and_then(codec_name), channels.and_then(channels_name)]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn channels_name(channels: u32) -> Option<String> {
    Some(match channels {
        0 => return None,
        1 => "Mono".to_owned(),
        2 => "Stereo".to_owned(),
        3 => "2.1".to_owned(),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        count => format!("{count} channels"),
    })
}

/// A track's label: its language and its title ("French · VFQ", the title alone when
/// it says the language), else "Audio 2" or "Subtitle 2" (`index` from 0); then the
/// codec and channels of an audio track, or a subtitle's flags ("(Forced, SDH)").
pub fn track_label(kind: TrackKind, details: &TrackDetails, index: usize) -> String {
    let language = details.language.as_deref().and_then(language_name);
    let title = informative_title(details, language.as_deref());
    let name = match (title, language) {
        (Some(title), Some(language))
            if !title.to_lowercase().contains(&language.to_lowercase()) =>
        {
            format!("{language} · {title}")
        }
        (Some(title), _) => title.to_owned(),
        (None, Some(language)) => language,
        (None, None) => match kind {
            TrackKind::Audio => format!("Audio {}", index + 1),
            TrackKind::Subtitle => format!("Subtitle {}", index + 1),
        },
    };
    match kind {
        TrackKind::Audio => match audio_format(details.codec.as_deref(), details.channels) {
            Some(format) => format!("{name} · {format}"),
            None => name,
        },
        TrackKind::Subtitle => {
            let flags: Vec<&str> = [
                is_forced(details).then_some("Forced"),
                is_hearing_impaired(details).then_some("SDH"),
                details.external.then_some("External"),
            ]
            .into_iter()
            .flatten()
            .collect();
            if flags.is_empty() {
                name
            } else {
                format!("{name} ({})", flags.join(", "))
            }
        }
    }
}

// The tracks to play first.

/// What the first choice knows of the title and the viewer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackPreferences {
    /// The movie's or the show's original language, when known (its `lang`).
    pub original_language: Option<String>,
    /// The viewer's language ([`preferred_language`]).
    pub preferred_language: Option<String>,
}

/// The viewer's picks in the player's menus, carried over to the next videos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackChoice {
    pub audio: Option<Track>,
    /// `Some(None)`: subtitles turned off.
    pub subtitle: Option<Option<Track>>,
}

/// The tracks of `kind` in a language, the file's default first.
fn tracks_of<'a>(tracks: &'a [Track], kind: TrackKind, language: Option<&str>) -> Vec<&'a Track> {
    let Some(language) = language.filter(|language| !normalize_language(language).is_empty())
    else {
        return Vec::new();
    };
    let mut matching: Vec<&Track> = tracks
        .iter()
        .filter(|track| track.kind == kind && same_language(&track.language, language))
        .collect();
    matching.sort_by_key(|track| !track.default);
    matching
}

/// The track in `previous`' language closest to it: with its Forced and SDH flags
/// first, the file's default first.
fn similar<'a>(tracks: &'a [Track], previous: &Track) -> Option<&'a Track> {
    let same_language = tracks_of(tracks, previous.kind, Some(&previous.language));
    let same_flags = same_language.iter().copied().find(|track| {
        track.forced == previous.forced && track.hearing_impaired == previous.hearing_impaired
    });
    same_flags.or_else(|| same_language.first().copied())
}

/// Full subtitles in a language (not forced), not SDH when there are others.
fn full_subtitles<'a>(tracks: &'a [Track], language: Option<&str>) -> Option<&'a Track> {
    let full: Vec<&Track> = tracks_of(tracks, TrackKind::Subtitle, language)
        .into_iter()
        .filter(|track| !track.forced)
        .collect();
    full.iter()
        .copied()
        .find(|track| !track.hearing_impaired)
        .or_else(|| full.first().copied())
}

/// The audio track to play: the closest to the viewer's earlier pick, else one in the
/// original language (the file's default when that is unknown), else in the viewer's
/// language, else the file's default, else the first. `tracks` may hold subtitles too.
pub fn choose_audio<'a>(
    tracks: &'a [Track],
    previous: Option<&Track>,
    preferences: &TrackPreferences,
) -> Option<&'a Track> {
    if let Some(track) = previous.and_then(|previous| similar(tracks, previous)) {
        return Some(track);
    }
    let audio = || tracks.iter().filter(|track| track.kind == TrackKind::Audio);
    let file_default = audio().find(|track| track.default);
    let original = match preferences.original_language.as_deref() {
        Some(language) if !normalize_language(language).is_empty() => {
            tracks_of(tracks, TrackKind::Audio, Some(language))
                .first()
                .copied()
        }
        _ => file_default,
    };
    original
        .or_else(|| {
            let language = preferences.preferred_language.as_deref();
            tracks_of(tracks, TrackKind::Audio, language)
                .first()
                .copied()
        })
        .or(file_default)
        .or_else(|| audio().next())
}

/// The subtitles to show, `None` for none. `previous` is the viewer's earlier pick
/// (`Some(None)`: turned off), followed in the closest track of its language; `audio`
/// the audio track playing. Without a pick:
/// - audio in the viewer's language: its forced subtitles, else none;
/// - else full subtitles in the viewer's language, else in the original language,
///   else none.
///
/// Without a viewer's language: the file's default subtitles, if any. `tracks` may
/// hold audio tracks too.
pub fn choose_subtitle<'a>(
    tracks: &'a [Track],
    previous: Option<Option<&Track>>,
    preferences: &TrackPreferences,
    audio: Option<&Track>,
) -> Option<&'a Track> {
    match previous {
        Some(None) => return None,
        Some(Some(previous)) => {
            if let Some(track) = similar(tracks, previous) {
                return Some(track);
            }
        }
        None => {}
    }
    let preferred = (preferences.preferred_language.as_deref())
        .filter(|language| !normalize_language(language).is_empty());
    let Some(preferred) = preferred else {
        return tracks
            .iter()
            .find(|track| track.kind == TrackKind::Subtitle && track.default);
    };
    if audio.is_some_and(|audio| same_language(&audio.language, preferred)) {
        return tracks_of(tracks, TrackKind::Subtitle, Some(preferred))
            .into_iter()
            .find(|track| track.forced);
    }
    full_subtitles(tracks, Some(preferred))
        .or_else(|| full_subtitles(tracks, preferences.original_language.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(language: Option<&str>, title: Option<&str>) -> TrackDetails {
        TrackDetails {
            language: language.map(str::to_owned),
            title: title.map(str::to_owned),
            ..TrackDetails::default()
        }
    }

    fn audio_label(
        language: Option<&str>,
        title: Option<&str>,
        codec: Option<&str>,
        channels: Option<u32>,
    ) -> String {
        let details = TrackDetails {
            codec: codec.map(str::to_owned),
            channels,
            ..details(language, title)
        };
        track_label(TrackKind::Audio, &details, 2)
    }

    fn subtitle_label(language: Option<&str>, title: Option<&str>, forced: Option<bool>) -> String {
        let details = TrackDetails {
            forced,
            ..details(language, title)
        };
        track_label(TrackKind::Subtitle, &details, 0)
    }

    #[test]
    fn normalizes_language_codes() {
        for (code, expected) in [
            ("fre", "fr"),
            ("fra", "fr"),
            ("en-US", "en"),
            ("pt_BR", "pt"),
            ("GER", "de"),
            ("und", ""),
            ("", ""),
            ("xyz", "xyz"),
        ] {
            assert_eq!(normalize_language(code), expected, "{code}");
        }
    }

    #[test]
    fn names_languages() {
        assert_eq!(language_name("eng").as_deref(), Some("English"));
        assert_eq!(language_name("fr-CA").as_deref(), Some("French"));
        assert_eq!(language_name("xyz").as_deref(), Some("XYZ"));
        assert_eq!(language_name("Klingon").as_deref(), Some("Klingon"));
        assert_eq!(language_name("und"), None);
        assert!(same_language("fre", "fr"));
        assert!(!same_language("en", "de"));
        assert!(!same_language("", ""));
        // Every ISO 639-1 language, by either of its ISO 639-2 codes.
        for (two, three) in [
            ("bn", "ben"),
            ("ml", "mal"),
            ("af", "afr"),
            ("sq", "alb"),
            ("sq", "sqi"),
        ] {
            assert!(same_language(two, three), "{two} {three}");
        }
        assert_eq!(language_name("ben").as_deref(), Some("Bengali"));
        assert_eq!(language_name("fil").as_deref(), Some("Filipino"));
        assert_eq!(normalize_language("tgl"), "tl");
    }

    #[test]
    fn matches_tracks_and_preferences_written_with_different_codes() {
        // Bengali audio tagged "ben", the title's language "bn".
        let tracks = [
            default(audio("en", "en")),
            audio("bn", "ben"),
            sub("bn-sub", "ben"),
            sub("ml-sub", "mal"),
        ];
        let bengali = preferences(Some("bn"), Some("ml"));
        let chosen = choose_audio(&tracks, None, &bengali);
        assert_eq!(id(chosen), some("bn"));
        assert_eq!(
            id(choose_subtitle(&tracks, None, &bengali, chosen)),
            some("ml-sub")
        );
        // No subtitles in the viewer's language: the original's.
        let afrikaans = preferences(Some("bn"), Some("afr"));
        assert_eq!(
            id(choose_subtitle(&tracks, None, &afrikaans, chosen)),
            some("bn-sub")
        );
    }

    #[test]
    fn the_viewers_language_is_the_setting_else_the_systems() {
        assert_eq!(
            preferred_language(Some("fre"), Some("en-US")).as_deref(),
            Some("fr")
        );
        assert_eq!(
            preferred_language(None, Some("en-US")).as_deref(),
            Some("en")
        );
        assert_eq!(
            preferred_language(Some(""), Some("de_DE")).as_deref(),
            Some("de")
        );
        assert_eq!(preferred_language(None, None), None);
        let languages = known_languages();
        assert_eq!(
            languages.first().map(|l| l.name.as_str()),
            Some("Abkhazian")
        );
        assert!(
            languages
                .windows(2)
                .all(|pair| pair[0].name <= pair[1].name)
        );
        assert!(
            languages
                .iter()
                .any(|l| l.code == "fr" && l.name == "French")
        );
    }

    #[test]
    fn labels_audio_tracks_with_their_format() {
        for (codec, channels, expected) in [
            (Some("eac3"), Some(6), "English · Dolby Digital Plus 5.1"),
            (
                Some("audio/eac3-joc"),
                Some(8),
                "English · Dolby Digital Plus Atmos 7.1",
            ),
            (Some("audio/true-hd"), Some(8), "English · Dolby TrueHD 7.1"),
            (Some("audio/vnd.dts.hd"), Some(6), "English · DTS-HD 5.1"),
            (Some("audio/mp4a-latm"), Some(2), "English · AAC Stereo"),
            (Some("pcm_s16le"), Some(1), "English · PCM Mono"),
            (Some("audio/x-unknown"), None, "English · UNKNOWN"),
            (None, Some(4), "English · 4 channels"),
            (None, None, "English"),
        ] {
            assert_eq!(audio_label(Some("eng"), None, codec, channels), expected);
        }
        assert_eq!(
            audio_label(Some("fre"), Some("VFQ"), Some("ac3"), Some(6)),
            "French · VFQ · Dolby Digital 5.1"
        );
        assert_eq!(
            audio_label(Some("en"), Some("English"), None, None),
            "English"
        );
        assert_eq!(
            audio_label(None, Some("Commentary"), None, None),
            "Commentary"
        );
        assert_eq!(audio_label(None, None, None, None), "Audio 3");
    }

    #[test]
    fn the_audio_format_alone_reads_like_the_label() {
        assert_eq!(
            audio_format(Some("eac3"), Some(6)).as_deref(),
            Some("Dolby Digital Plus 5.1")
        );
        assert_eq!(audio_format(Some("aac"), None).as_deref(), Some("AAC"));
        assert_eq!(audio_format(None, Some(2)).as_deref(), Some("Stereo"));
        assert_eq!(audio_format(Some(" "), Some(0)), None);
    }

    #[test]
    fn labels_subtitles_with_forced_and_sdh_from_the_flags_or_the_title() {
        assert_eq!(
            subtitle_label(Some("en"), None, Some(true)),
            "English (Forced)"
        );
        assert_eq!(
            subtitle_label(Some("en"), Some("SDH"), None),
            "English (SDH)"
        );
        assert_eq!(
            subtitle_label(Some("en"), Some("English SDH"), None),
            "English (SDH)"
        );
        assert_eq!(
            subtitle_label(Some("fr"), Some("Forced (French)"), None),
            "French (Forced)"
        );
        // The engine's flag wins over the title.
        assert_eq!(
            subtitle_label(Some("en"), Some("Forced"), Some(false)),
            "English"
        );
        assert_eq!(subtitle_label(None, None, None), "Subtitle 1");
        let external = TrackDetails {
            external: true,
            hearing_impaired: Some(true),
            ..details(Some("eng"), None)
        };
        assert_eq!(
            track_label(TrackKind::Subtitle, &external, 0),
            "English (SDH, External)"
        );
    }

    #[test]
    fn reads_forced_in_other_languages_as_a_whole_word() {
        for (language, title, expected) in [
            ("fr", "Forcés", "French (Forced)"),
            ("fr", "VFF forcé", "French · VFF forcé (Forced)"),
            ("es", "Forzados", "Spanish (Forced)"),
            ("de", "Erzwungen", "German (Forced)"),
            ("fr", "Complets", "French · Complets"),
            ("en", "Unforced", "English · Unforced"),
            ("fr", "Forcément", "French · Forcément"),
        ] {
            assert_eq!(subtitle_label(Some(language), Some(title), None), expected);
        }
    }

    #[test]
    fn builds_tracks_and_tells_apart_those_named_alike() {
        let listed = tracks([
            (
                TrackKind::Subtitle,
                "1".to_owned(),
                details(Some("en"), None),
            ),
            (
                TrackKind::Subtitle,
                "2".to_owned(),
                details(Some("eng"), None),
            ),
            (
                TrackKind::Audio,
                "1".to_owned(),
                details(Some("en"), Some("Forced")),
            ),
            (
                TrackKind::Subtitle,
                "3".to_owned(),
                TrackDetails {
                    default: true,
                    ..details(Some("fre"), Some("Forced"))
                },
            ),
        ]);
        let labels: Vec<&str> = listed.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "English · Track 1",
                "English · Track 2",
                "English",
                "French (Forced)"
            ]
        );
        assert_eq!(
            listed[3],
            Track {
                kind: TrackKind::Subtitle,
                id: "3".to_owned(),
                label: "French (Forced)".to_owned(),
                language: "fr".to_owned(),
                default: true,
                forced: true,
                hearing_impaired: false,
            }
        );
        // An audio track is never forced.
        assert!(!listed[2].forced);
    }

    fn track(kind: TrackKind, id: &str, language: &str) -> Track {
        Track {
            kind,
            id: id.to_owned(),
            label: id.to_owned(),
            language: language.to_owned(),
            default: false,
            forced: false,
            hearing_impaired: false,
        }
    }

    fn audio(id: &str, language: &str) -> Track {
        track(TrackKind::Audio, id, language)
    }

    fn sub(id: &str, language: &str) -> Track {
        track(TrackKind::Subtitle, id, language)
    }

    fn default(track: Track) -> Track {
        Track {
            default: true,
            ..track
        }
    }

    fn forced(track: Track) -> Track {
        Track {
            forced: true,
            ..track
        }
    }

    fn sdh(track: Track) -> Track {
        Track {
            hearing_impaired: true,
            ..track
        }
    }

    fn preferences(original: Option<&str>, preferred: Option<&str>) -> TrackPreferences {
        TrackPreferences {
            original_language: original.map(str::to_owned),
            preferred_language: preferred.map(str::to_owned),
        }
    }

    fn id(track: Option<&Track>) -> Option<String> {
        track.map(|track| track.id.clone())
    }

    fn some(id: &str) -> Option<String> {
        Some(id.to_owned())
    }

    #[test]
    fn audio_is_the_files_default_else_the_first() {
        let none = TrackPreferences::default();
        let tracks = [
            audio("en", "en"),
            default(audio("fr", "fr")),
            audio("fr-commentary", "fr"),
        ];
        assert_eq!(id(choose_audio(&tracks, None, &none)), some("fr"));
        let two = [audio("a", "en"), audio("b", "de")];
        assert_eq!(id(choose_audio(&two, None, &none)), some("a"));
        assert_eq!(choose_audio(&[], None, &none), None);
        // The viewer's earlier pick, in its language.
        let picked = |track: Track| id(choose_audio(&tracks, Some(&track), &none));
        assert_eq!(picked(audio("old", "eng")), some("en"));
        assert_eq!(picked(audio("old", "de")), some("fr"));
    }

    #[test]
    fn subtitles_are_the_files_default_without_a_viewers_language() {
        let none = TrackPreferences::default();
        let tracks = [
            default(forced(sub("en-forced", "en"))),
            sub("en", "en"),
            sdh(sub("en-sdh", "en")),
            sub("fr", "fr"),
        ];
        assert_eq!(
            id(choose_subtitle(&tracks, None, &none, None)),
            some("en-forced")
        );
        assert_eq!(choose_subtitle(&[sub("fr", "fr")], None, &none, None), None);
        // Turned off stays off.
        assert_eq!(choose_subtitle(&tracks, Some(None), &none, None), None);
        // The earlier pick's language, Forced and SDH.
        let picked = |track: Track| id(choose_subtitle(&tracks, Some(Some(&track)), &none, None));
        assert_eq!(picked(sub("old", "eng")), some("en"));
        assert_eq!(picked(sdh(sub("old", "en"))), some("en-sdh"));
        assert_eq!(picked(forced(sub("old", "fre"))), some("fr"));
        assert_eq!(picked(sub("old", "de")), some("en-forced"));
    }

    #[test]
    fn audio_is_the_original_else_the_viewers_language() {
        let tracks = [
            audio("en", "eng"),
            default(audio("fr", "fre")),
            audio("ja", "jpn"),
        ];
        let choose = |original, preferred| {
            id(choose_audio(
                &tracks,
                None,
                &preferences(original, preferred),
            ))
        };
        assert_eq!(choose(Some("ja"), Some("en")), some("ja"));
        assert_eq!(choose(Some("ko"), Some("en")), some("en"));
        assert_eq!(choose(Some("ko"), Some("de")), some("fr"));
        // An unknown original: the file's default.
        assert_eq!(choose(None, Some("en")), some("fr"));
        let without_default = [audio("a", "de"), audio("b", "en")];
        let chosen = choose_audio(&without_default, None, &preferences(None, Some("en")));
        assert_eq!(id(chosen), some("b"));
        // The viewer's earlier pick first.
        let picked = audio("old", "en");
        let chosen = choose_audio(&tracks, Some(&picked), &preferences(Some("ja"), None));
        assert_eq!(id(chosen), some("en"));
    }

    #[test]
    fn subtitles_follow_the_audio_and_the_viewers_language() {
        let tracks = [
            forced(sub("en-forced", "en")),
            default(sdh(sub("en-sdh", "en"))),
            sub("en", "en"),
            sub("ja", "ja"),
        ];
        let japanese = preferences(Some("ja"), Some("en"));
        let choose = |tracks: &[Track], audio: Track| {
            id(choose_subtitle(tracks, None, &japanese, Some(&audio)))
        };
        // Foreign audio: full subtitles in the viewer's language, SDH only without others.
        assert_eq!(choose(&tracks, audio("a", "ja")), some("en"));
        assert_eq!(
            choose(&[sdh(sub("sdh", "en"))], audio("a", "ja")),
            some("sdh")
        );
        // Else in the original language, else none.
        let other = [sub("ja", "jpn"), sub("de", "de")];
        assert_eq!(choose(&other, audio("a", "ja")), some("ja"));
        assert_eq!(choose(&[sub("de", "de")], audio("a", "ja")), None);
        assert_eq!(
            choose(&[forced(sub("ja-forced", "ja"))], audio("a", "ja")),
            None
        );
        // Audio in the viewer's language: only forced subtitles.
        assert_eq!(choose(&tracks, audio("a", "eng")), some("en-forced"));
        let unforced = [sub("en", "en"), sub("ja", "ja")];
        assert_eq!(choose(&unforced, audio("a", "en")), None);
        // The earlier pick, and off stays off.
        let picked = sub("old", "ja");
        let english = audio("a", "en");
        let chosen = choose_subtitle(&tracks, Some(Some(&picked)), &japanese, Some(&english));
        assert_eq!(id(chosen), some("ja"));
        let japanese_audio = audio("a", "ja");
        let chosen = choose_subtitle(&tracks, Some(None), &japanese, Some(&japanese_audio));
        assert_eq!(chosen, None);
    }

    #[test]
    fn skips_french_forced_subtitles_for_full_ones_under_foreign_audio() {
        let listed = tracks(
            ["Forcés", "Complets", "Doublage"]
                .into_iter()
                .enumerate()
                .map(|(index, title)| {
                    (
                        TrackKind::Subtitle,
                        index.to_string(),
                        details(Some("fr"), Some(title)),
                    )
                }),
        );
        let english = Track::new(TrackKind::Audio, "a", &details(Some("en"), None), 0);
        let french = preferences(Some("en"), Some("fr"));
        let chosen = choose_subtitle(&listed, None, &french, Some(&english));
        assert_eq!(id(chosen), some("1"));
    }

    #[test]
    fn an_original_language_title_plays_with_full_subtitles_in_the_viewers() {
        // An English movie dubbed in French (the file's default), for a French viewer.
        let listed = [
            default(audio("1", "fr")),
            audio("2", "en"),
            forced(sub("1", "fr")),
            sub("2", "fr"),
            sdh(sub("3", "en")),
        ];
        let french = preferences(Some("en"), Some("fr"));
        let audio = choose_audio(&listed, None, &french);
        assert_eq!(id(audio), some("2"));
        assert_eq!(
            id(choose_subtitle(&listed, None, &french, audio)),
            some("2")
        );
        // A French movie: French audio, forced French subtitles.
        let french_movie = preferences(Some("fr"), Some("fr"));
        let audio = choose_audio(&listed, None, &french_movie);
        assert_eq!(id(audio), some("1"));
        assert_eq!(
            id(choose_subtitle(&listed, None, &french_movie, audio)),
            some("1")
        );
    }
}
