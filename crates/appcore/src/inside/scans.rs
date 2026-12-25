//! Reading scanned pages, whose text is only in a picture: whether, and in which languages. Each
//! language's model is a file of its own, downloaded once it is chosen.

/// A language that can be read, and its model.
#[derive(Debug, PartialEq, Eq)]
pub struct Language {
    pub name: &'static str,
    /// Its two letters (ISO 639-1).
    pub code: &'static str,
    /// What Tesseract calls its model, `<model>.traineddata`.
    pub model: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

const fn language(
    name: &'static str,
    code: &'static str,
    model: &'static str,
    bytes: u64,
    sha256: &'static str,
) -> Language {
    Language {
        name,
        code,
        model,
        bytes,
        sha256,
    }
}

/// Where Google's models for Tesseract are, the fast ones: on made-up scans the larger ones
/// (`tessdata_best`) read 1 to 2% more of the words, in more than twice the time.
const TESSDATA: &str = "https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/\
                        87416418657359cb625c412a48b6e1d6d41c29bd";
/// Google's model for Hebrew read 90% of the words of made-up scans, and this one 98%, and English
/// as well as the one for that (2026-12-25). Earlier versions than 2.2 are not free to use.
const RIVOK: &str = "https://github.com/RivoksLab/tesseract-heb-rivok/releases/download/v2.2";

/// By name. Chinese, Japanese and Thai are not here: the index of words has none of scripts written
/// without spaces, so nothing read in them would be found.
pub const LANGUAGES: &[Language] = &[
    language(
        "Arabic",
        "ar",
        "ara",
        1_432_056,
        "e3206d3dc87fd50c24a0fb9f01838615911d25168f4e64415244b67d2bb3e729",
    ),
    language(
        "Bulgarian",
        "bg",
        "bul",
        1_675_212,
        "aebc9b0fcc8cfaf8a9f38a02bb7b85052bd850744696a2c11cf0081820e5b21e",
    ),
    language(
        "Croatian",
        "hr",
        "hrv",
        4_103_348,
        "9e515d9832ce259dbab550b1cc6b998f8b929faf2edacaaca981b05adb130571",
    ),
    language(
        "Czech",
        "cs",
        "ces",
        3_795_684,
        "934bcaf97ef3348413263331131c9fa7f55f30db333c711929c124fb635f7e1b",
    ),
    language(
        "Danish",
        "da",
        "dan",
        2_580_059,
        "acb1fd074487a31d1294fcdfd7d7c673467ffd8aeacb2ccd61ebcbf04eb4e2fa",
    ),
    language(
        "Dutch",
        "nl",
        "nld",
        6_050_296,
        "ced0e5e046a84c908a6aa7accbef9a232c4a5d9a8276691b81c6ee64d02963f6",
    ),
    language(
        "English",
        "en",
        "eng",
        4_113_088,
        "7d4322bd2a7749724879683fc3912cb542f19906c83bcc1a52132556427170b2",
    ),
    language(
        "Estonian",
        "et",
        "est",
        4_458_101,
        "515d4a773682b286369511e83fe412bcff16a92a886f99c761c1d760a7e30456",
    ),
    language(
        "Finnish",
        "fi",
        "fin",
        7_865_732,
        "61a04cd62b507c3d9ae0e1cda399e6715ebf49dea9df47897c8acdcd3bd3e13c",
    ),
    language(
        "French",
        "fr",
        "fra",
        1_130_365,
        "ced037562e8c80c13122dece28dd477d399af80911a28791a66a63ac1e3445ca",
    ),
    language(
        "German",
        "de",
        "deu",
        1_525_436,
        "19d219bbb6672c869d20a9636c6816a81eb9a71796cb93ebe0cb1530e2cdb22d",
    ),
    language(
        "Greek",
        "el",
        "ell",
        1_419_514,
        "4fba8a0b461038d51f1c20d043d4f2ac38c4e778f1b90830847f7bd8fa3ba726",
    ),
    language(
        "Hebrew",
        "he",
        "heb_rivok",
        5_679_029,
        "48119fd81f779b3644103b5726f7e08bedfd33cc7f34fa33e13d8cc13ec56d3e",
    ),
    language(
        "Hindi",
        "hi",
        "hin",
        1_122_751,
        "4c73ffc59d497c186b19d1e90f5d721d678ea6b2e277b719bee4e2af12271825",
    ),
    language(
        "Hungarian",
        "hu",
        "hun",
        5_296_273,
        "35067e7cfe102dcdc953f9a758fdfaa6296b17a1ee6d874ee780fa306430b9fb",
    ),
    language(
        "Indonesian",
        "id",
        "ind",
        1_122_661,
        "69786901da87ab8766c1ea7fbb10b28f2110c14da3f6c8f2735df131fba95d88",
    ),
    language(
        "Italian",
        "it",
        "ita",
        2_701_314,
        "b8f89e1e785118dac4d51ae042c029a64edb5c3ee42ef73027a6d412748d8827",
    ),
    language(
        "Korean",
        "ko",
        "kor",
        1_677_415,
        "6b85e11d9bbf07863b97b3523b1b112844c43e713df8b66418a081fd1060b3b2",
    ),
    language(
        "Latvian",
        "lv",
        "lav",
        2_717_247,
        "7d9eaf22254b381f18b806cd6cb647862a397a7221adbce3e22cc421793a8847",
    ),
    language(
        "Lithuanian",
        "lt",
        "lit",
        3_154_896,
        "1e383df5b055583bc01cb5764ecdf74c540753f2cb3f8205e7105361da4bc989",
    ),
    language(
        "Norwegian",
        "no",
        "nor",
        3_610_079,
        "0451eb4f8049ae78196806bf878a389a2f40f1386fe038568cf4441226ba6ef2",
    ),
    language(
        "Persian",
        "fa",
        "fas",
        431_500,
        "db1c0a91208aff00d3cf1ed2c1d23f76419afd5f024688b4f71adc3f2ce4a505",
    ),
    language(
        "Polish",
        "pl",
        "pol",
        4_765_518,
        "c4476cdbc0e33d898d32345122b7be1cbf85ace15f920f06c7714756e1ef79b2",
    ),
    language(
        "Portuguese",
        "pt",
        "por",
        1_982_756,
        "c4932b937207a9514b7514d518b931a99938c02a28a5a5a553f8599ed58b7deb",
    ),
    language(
        "Romanian",
        "ro",
        "ron",
        2_376_323,
        "9adfde6b51ba4b97efd10ea37c3070fd3fc2bad7815e81f5c3c198cd96216cc9",
    ),
    language(
        "Russian",
        "ru",
        "rus",
        3_861_738,
        "e16e5e036cce1d9ec2b00063cf8b54472625b9e14d893a169e2b0dedeb4df225",
    ),
    language(
        "Serbian",
        "sr",
        "srp",
        2_149_931,
        "aa41ae3d9cc705e60d398ab38a5c3cc8b772c0d420c7d4f0859beb13d0e321b6",
    ),
    language(
        "Slovak",
        "sk",
        "slk",
        4_427_661,
        "fbcc400a9c74c6a13d922fcb1211b655d1b165387b675ed75cd2dbd756b974a5",
    ),
    language(
        "Slovenian",
        "sl",
        "slv",
        3_003_829,
        "b937632c17ce5fdf20535d25feec044da10a0c4c8234f4302d5606fd671cf60d",
    ),
    language(
        "Spanish",
        "es",
        "spa",
        2_294_433,
        "6f2e04d02774a18f01bed44b1111f2cd7f3ba7ac9dc4373cd3f898a40ea6b464",
    ),
    language(
        "Swedish",
        "sv",
        "swe",
        4_167_034,
        "f7304988d41f833efebcc2d529df54b1903ecebbc3da1faabd19a0fddd4fe586",
    ),
    language(
        "Turkish",
        "tr",
        "tur",
        4_550_554,
        "7393381111e1152420fc4092cb44eef4237580d21b92bf30d7d221aad192c6b7",
    ),
    language(
        "Ukrainian",
        "uk",
        "ukr",
        3_825_102,
        "d59e53e2bded32f4445f124b4b00240fcac7e8044c003ab822ccb94f0b3db59b",
    ),
    language(
        "Vietnamese",
        "vi",
        "vie",
        531_275,
        "79df64caf7bcfb2a27df5042ecb6121e196eada34da774956995747636d5bfa1",
    ),
    language(
        "Yiddish",
        "yi",
        "yid",
        545_606,
        "f9a3d74076460a505dc0c6b59a0f5bd1108c6436d570954223b3695988d1666d",
    ),
];

impl Language {
    pub fn file(&self) -> String {
        format!("{}.traineddata", self.model)
    }

    pub fn url(&self) -> String {
        let from = if self.model == "heb_rivok" {
            RIVOK
        } else {
            TESSDATA
        };
        format!("{from}/{}", self.file())
    }

    /// Whether its model reads English too.
    fn reads_english(&self) -> bool {
        self.model == "heb_rivok"
    }

    fn of(code: &str) -> Option<&'static Language> {
        LANGUAGES.iter().find(|l| l.code == code)
    }
}

/// What the person chose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scans {
    pub on: bool,
    /// By name.
    pub languages: Vec<&'static Language>,
}

impl Scans {
    /// The languages to start with: English, and those of the keyboards there are, by what the
    /// system calls each and its two letters.
    pub fn start_with(keyboards: &[(String, String)]) -> Vec<&'static Language> {
        let typed = |l: &&Language| {
            let is = |(name, code): &(String, String)| {
                name.starts_with(l.name) || code.eq_ignore_ascii_case(l.code)
            };
            l.code == "en" || keyboards.iter().any(is)
        };
        LANGUAGES.iter().filter(typed).collect()
    }

    pub fn turn(&mut self, language: &'static Language, on: bool) {
        self.languages.retain(|l| *l != language);
        if on {
            self.languages.push(language);
            self.languages.sort_by_key(|l| l.name);
        }
    }

    /// The languages whose models read a page, in the order they are tried: English last, which
    /// makes Latin words of any letters, and not at all beside one that reads it too, as each
    /// takes its time.
    pub fn models(&self) -> Vec<&'static Language> {
        let english = |l: &&Language| l.code == "en";
        let all = self.languages.iter().copied();
        let (mut last, mut models): (Vec<_>, Vec<_>) = all.partition(english);
        if !models.iter().any(|l| l.reads_english()) {
            models.append(&mut last);
        }
        models
    }

    /// Its line in the list of folders ([`super::Chosen::to_text`]), which has too few fields to
    /// be a folder's; none before anything was chosen.
    pub(super) fn to_line(&self) -> Option<String> {
        let codes: Vec<&str> = self.languages.iter().map(|l| l.code).collect();
        let on = if self.on { "scans" } else { "no-scans" };
        (self.on || !codes.is_empty()).then(|| format!("{on}\t{}\n", codes.join(",")))
    }

    pub(super) fn from_line(line: &str) -> Option<Scans> {
        let (on, codes) = line.split_once('\t')?;
        let on = match on {
            "scans" => true,
            "no-scans" => false,
            _ => return None,
        };
        let mut scans = Scans {
            on,
            languages: Vec::new(),
        };
        let languages = codes.split(',').filter_map(Language::of);
        languages.for_each(|l| scans.turn(l, true));
        Some(scans)
    }
}

/// Where a language's model is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Model {
    Here,
    /// So many bytes of it are.
    Coming(u64),
    /// Why it could not be fetched.
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(codes: &str) -> Scans {
        Scans::from_line(&format!("scans\t{codes}")).unwrap()
    }

    #[test]
    fn languages_are_listed_by_name_each_once() {
        assert!(LANGUAGES.is_sorted_by(|a, b| a.name < b.name));
        for l in LANGUAGES {
            assert_eq!(Language::of(l.code), Some(l), "two of {}", l.code);
            assert!(l.sha256.len() == 64 && l.url().ends_with(&l.file()));
        }
    }

    #[test]
    fn english_is_tried_last_and_not_beside_a_model_that_reads_it() {
        let models =
            |codes: &str| -> Vec<&str> { of(codes).models().iter().map(|l| l.model).collect() };
        assert_eq!(models("en"), ["eng"]);
        assert_eq!(models("ru,en,fr"), ["fra", "rus", "eng"]);
        assert_eq!(models("en,he"), ["heb_rivok"]);
    }

    #[test]
    fn the_first_languages_are_those_of_the_keyboards() {
        let keyboards = [("Hebrew (phonetic)", "HE"), ("Deutsch", "DE"), ("us", "US")];
        let keyboards = keyboards.map(|(n, c)| (n.to_string(), c.to_string()));
        let names: Vec<&str> = Scans::start_with(&keyboards)
            .iter()
            .map(|l| l.name)
            .collect();
        assert_eq!(names, ["English", "German", "Hebrew"]);
    }

    #[test]
    fn what_is_chosen_is_kept_as_a_line() {
        for (codes, on) in [("en,he", true), ("en", false), ("", true)] {
            let scans = Scans { on, ..of(codes) };
            let line = scans.to_line().unwrap();
            assert_eq!(Scans::from_line(line.trim_end_matches('\n')), Some(scans));
        }
        assert_eq!(Scans::default().to_line(), None);
        assert_eq!(Scans::from_line("on\t/a\tdocuments"), None);
        assert_eq!(
            of("en,xx").languages.len(),
            1,
            "one that a later version has"
        );
    }
}
