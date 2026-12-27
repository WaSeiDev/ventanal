//! Idiomas. Los textos se escriben en español en el código con `tr!` y `trn!`; las traducciones
//! están en `po/*.po` y van dentro del ejecutable.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;

/// Para añadir un idioma: su archivo en `po/` y una línea aquí.
const CATALOGS: [(&str, &str); 1] = [("en", include_str!("../po/en.po"))];
const SOURCE: &str = "es";
/// Lo que ve quien usa un idioma sin traducir, o lo que le falte a una traducción.
const FALLBACK: &str = "en";

/// Traduce un texto fijo, o lo rellena: `tr!("No se encuentra «{name}»", name = x)`.
#[macro_export]
macro_rules! tr {
    ($id:literal) => { $crate::i18n::text($id) };
    ($id:literal, $($key:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::text($id), &[$((stringify!($key), &$value as &dyn std::fmt::Display)),+])
    };
}

/// Igual, según la cantidad: `trn!("{n} archivo", "{n} archivos", n)`.
#[macro_export]
macro_rules! trn {
    ($one:literal, $many:literal, $n:expr $(, $key:ident = $value:expr)* $(,)?) => {{
        let n = $n;
        $crate::i18n::fill(
            $crate::i18n::plural($one, $many, n),
            &[("n", &n as &dyn std::fmt::Display) $(, (stringify!($key), &$value as &dyn std::fmt::Display))*],
        )
    }};
}

/// Marca un texto de una tabla constante, que se traduce al usarlo con `i18n::text`.
#[macro_export]
macro_rules! mark {
    ($id:literal) => { $id };
}

struct Catalog {
    texts: HashMap<&'static str, Vec<&'static str>>,
    plural: String,
}

/// Por orden de preferencia. Vacío: el español del código.
static ACTIVE: OnceLock<Vec<Catalog>> = OnceLock::new();

/// Elige el idioma según LANGUAGE, LC_ALL, LC_MESSAGES o LANG.
pub fn init() {
    let wanted: Vec<String> = gtk::glib::language_names().iter().map(|n| n.to_string()).collect();
    let find = |code: &&str| CATALOGS.iter().find(|c| c.0 == *code).map(|c| parse(c.1));
    let _ = ACTIVE.set(choose(&wanted).iter().filter_map(find).collect());
}

fn choose(wanted: &[String]) -> Vec<&'static str> {
    for name in wanted {
        let name = name.split(['.', '@']).next().unwrap_or_default();
        let short = name.split('_').next().unwrap_or_default();
        if short == SOURCE {
            return Vec::new();
        }
        if let Some((code, _)) = CATALOGS.iter().find(|c| c.0 == name).or(CATALOGS.iter().find(|c| c.0 == short)) {
            return if *code == FALLBACK { vec![FALLBACK] } else { vec![code, FALLBACK] };
        }
    }
    vec![FALLBACK]
}

fn active() -> &'static [Catalog] {
    ACTIVE.get().map_or(&[], Vec::as_slice)
}

pub fn text(id: &'static str) -> &'static str {
    active().iter().find_map(|c| c.texts.get(id)?.first().copied()).unwrap_or(id)
}

pub fn plural(one: &'static str, many: &'static str, n: usize) -> &'static str {
    let found = active().iter().find_map(|c| {
        let forms = c.texts.get(one)?;
        forms.get(evaluate(&c.plural, n as u64)? as usize).copied()
    });
    found.unwrap_or(if n == 1 { one } else { many })
}

/// Pone cada valor en su `{hueco}`. De una pasada: un archivo puede llamarse «{name}».
pub fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let hole = rest.find('}').and_then(|end| {
            let value = values.iter().find(|v| v.0 == &rest[1..end])?.1;
            Some((end, value))
        });
        match hole {
            Some((end, value)) => {
                out.push_str(&value.to_string());
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

// --- Archivos .po ---

/// Lee un catálogo. Lo que está sin traducir o marcado como dudoso («fuzzy») no cuenta.
fn parse(source: &str) -> Catalog {
    let mut catalog = Catalog { texts: HashMap::new(), plural: "n != 1".into() };
    for block in source.split("\n\n") {
        let mut fields: Vec<(&str, String)> = Vec::new();
        let mut fuzzy = false;
        for line in block.lines().map(str::trim) {
            if let Some(flags) = line.strip_prefix("#,") {
                fuzzy |= flags.contains("fuzzy");
            } else if line.starts_with('"') {
                if let Some(last) = fields.last_mut() {
                    last.1 += &unquote(line);
                }
            } else if line.starts_with("msg")
                && let Some((key, value)) = line.split_once(' ')
            {
                fields.push((key, unquote(value)));
            }
        }
        let Some((_, id)) = fields.iter().find(|f| f.0 == "msgid").cloned() else { continue };
        let texts: Vec<String> =
            fields.into_iter().filter(|f| f.0.starts_with("msgstr")).map(|f| f.1).collect();
        if id.is_empty() {
            let rule = texts.first().and_then(|t| t.split_once("plural=")?.1.split(';').next().map(str::to_owned));
            catalog.plural = rule.unwrap_or(catalog.plural);
        } else if !fuzzy && !texts.is_empty() && texts.iter().all(|t| !t.is_empty()) {
            // Se cargan una vez y duran lo que el programa.
            let texts = texts.into_iter().map(|t| &*t.leak()).collect();
            catalog.texts.insert(id.leak(), texts);
        }
    }
    catalog
}

fn unquote(text: &str) -> String {
    let inner = text.trim().strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or_default();
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some(other) => other,
                None => break,
            },
            other => other,
        });
    }
    out
}

// --- Regla de plurales: una expresión de C sobre «n» ---

/// `None` si la regla está mal escrita.
fn evaluate(rule: &str, n: u64) -> Option<u64> {
    let mut parser = Rule { rest: rule, n };
    let value = parser.ternary()?;
    parser.rest.trim().is_empty().then_some(value)
}

struct Rule<'a> {
    rest: &'a str,
    n: u64,
}

impl Rule<'_> {
    /// De menos a más prioridad. En cada nivel, los más largos primero.
    const LEVELS: [&'static [&'static str]; 5] = [&["||"], &["&&"], &["==", "!="], &["<=", ">=", "<", ">"], &["%"]];

    fn eat(&mut self, token: &str) -> bool {
        match self.rest.trim_start().strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn ternary(&mut self) -> Option<u64> {
        let condition = self.binary(0)?;
        if !self.eat("?") {
            return Some(condition);
        }
        let yes = self.ternary()?;
        if !self.eat(":") {
            return None;
        }
        let no = self.ternary()?;
        Some(if condition != 0 { yes } else { no })
    }

    fn binary(&mut self, level: usize) -> Option<u64> {
        let Some(operators) = Self::LEVELS.get(level) else { return self.atom() };
        let mut left = self.binary(level + 1)?;
        while let Some(operator) = operators.iter().find(|o| self.eat(o)) {
            let right = self.binary(level + 1)?;
            left = match *operator {
                "||" => u64::from(left != 0 || right != 0),
                "&&" => u64::from(left != 0 && right != 0),
                "==" => u64::from(left == right),
                "!=" => u64::from(left != right),
                "<=" => u64::from(left <= right),
                ">=" => u64::from(left >= right),
                "<" => u64::from(left < right),
                ">" => u64::from(left > right),
                _ => left.checked_rem(right)?,
            };
        }
        Some(left)
    }

    fn atom(&mut self) -> Option<u64> {
        if self.eat("(") {
            let value = self.ternary()?;
            return self.eat(")").then_some(value);
        }
        if self.eat("n") {
            return Some(self.n);
        }
        let text = self.rest.trim_start();
        let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        self.rest = &text[digits..];
        text[..digits].parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    #[test]
    fn language_choice() {
        let choose = |names: &str| choose(&names.split(':').map(str::to_owned).collect::<Vec<_>>());
        assert!(choose("es_ES.UTF-8:es_ES:es:C").is_empty());
        assert!(choose("es_MX:en_US:C").is_empty());
        assert_eq!(choose("en_GB.UTF-8:en_GB:en:C"), ["en"]);
        // Sin traducción al húngaro, se respeta el segundo idioma de la lista.
        assert!(choose("hu:es:C").is_empty());
        assert_eq!(choose("hu_HU:hu:C"), ["en"]);
        assert_eq!(choose("C"), ["en"]);
    }

    #[test]
    fn filling() {
        assert_eq!(fill("{a} y {b}", &[("a", &"{b}"), ("b", &2)]), "{b} y 2");
        assert_eq!(fill("{x} { {a", &[("a", &1)]), "{x} { {a");
        assert_eq!(crate::trn!("{n} cosa en {place}", "{n} cosas en {place}", 3, place = "ñ"), "3 cosas en ñ");
    }

    #[test]
    fn plural_rules() {
        let polish = "(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2)";
        let forms: Vec<_> = [1, 2, 5, 12, 22, 25].iter().map(|n| evaluate(polish, *n)).collect();
        assert_eq!(forms, [Some(0), Some(1), Some(2), Some(2), Some(1), Some(2)]);
        assert_eq!(evaluate("n > 1", 1), Some(0));
        assert_eq!(evaluate("0", 7), Some(0));
        for bad in ["n >", "n % 0", "(n", "n ? 1", "hola", ""] {
            assert_eq!(evaluate(bad, 1), None, "{bad}");
        }
    }

    #[test]
    fn po_files() {
        let text = "msgid \"\"\nmsgstr \"\"\n\"Plural-Forms: nplurals=2; plural=(n > 1);\\n\"\n\n\
            #: a.rs:1\nmsgid \"uno \"\n\"dos\"\nmsgstr \"one\\n\\\"two\\\"\"\n\n\
            #, fuzzy\nmsgid \"dudoso\"\nmsgstr \"x\"\n\nmsgid \"vacío\"\nmsgstr \"\"\n\n\
            msgid \"{n} a\"\nmsgid_plural \"{n} b\"\nmsgstr[0] \"A\"\nmsgstr[1] \"B\"\n\n#~ msgid \"viejo\"\n#~ msgstr \"old\"\n";
        let catalog = parse(text);
        assert_eq!(catalog.plural, "(n > 1)");
        assert_eq!(catalog.texts["uno dos"], ["one\n\"two\""]);
        assert_eq!(catalog.texts["{n} a"], ["A", "B"]);
        assert_eq!(catalog.texts.len(), 2);
    }

    /// Textos marcados en el código, con su plural si lo tienen.
    fn marked() -> BTreeSet<(String, Option<String>)> {
        let mut found = BTreeSet::new();
        for file in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src")).unwrap() {
            let path = file.unwrap().path();
            if !path.extension().is_some_and(|e| e == "rs") || path.ends_with("i18n.rs") {
                continue;
            }
            let code = std::fs::read_to_string(&path).unwrap();
            for macro_name in ["tr!(", "trn!(", "mark!("] {
                for (at, _) in code.match_indices(macro_name) {
                    // `include_str!(` también acaba en `tr!(`.
                    if code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    let (id, rest) = literal(&code[at + macro_name.len()..]).expect("tr! necesita un texto literal");
                    let many = (macro_name == "trn!(").then(|| literal(rest.trim_start_matches(',')).unwrap().0);
                    found.insert((id, many));
                }
            }
        }
        found
    }

    fn literal(code: &str) -> Option<(String, &str)> {
        let code = code.trim_start();
        let inner = code.strip_prefix('"')?;
        let mut escaped = false;
        let end = inner.find(|c| {
            let end = c == '"' && !escaped;
            escaped = c == '\\' && !escaped;
            end
        })?;
        Some((unquote(&code[..end + 2]), &inner[end + 1..]))
    }

    fn holes(text: &str) -> BTreeSet<&str> {
        text.split('{').skip(1).filter_map(|t| Some(t.split_once('}')?.0)).collect()
    }

    #[test]
    fn every_language_file_is_registered() {
        let files = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("po")).unwrap();
        let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
        let found: BTreeSet<String> = names.filter_map(|n| Some(n.strip_suffix(".po")?.to_owned())).collect();
        assert_eq!(found, CATALOGS.iter().map(|c| c.0.to_owned()).collect());
    }

    #[test]
    fn translations_are_sound() {
        let marked = marked();
        assert!(marked.len() > 100);
        for (language, source) in CATALOGS {
            let catalog = parse(source);
            let forms = (0..200).map(|n| evaluate(&catalog.plural, n).expect("regla de plurales")).max().unwrap() + 1;
            for (id, many) in &marked {
                let Some(texts) = catalog.texts.get(id.as_str()) else {
                    // El inglés es la reserva de los demás: no puede faltarle nada.
                    assert_ne!(language, FALLBACK, "sin traducir: {id:?}");
                    continue;
                };
                assert_eq!(texts.len() as u64, if many.is_some() { forms } else { 1 }, "{language}: {id:?}");
                for text in texts {
                    assert_eq!(holes(text), holes(id), "{language}: {id:?}");
                }
            }
            for id in catalog.texts.keys() {
                assert!(marked.iter().any(|m| m.0 == *id), "{language}: sobra {id:?}");
            }
        }
    }
}
