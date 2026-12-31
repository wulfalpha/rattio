use std::collections::HashMap;

use ratatui::style::{Color, Modifier};
use ratatui::widgets::BorderType;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TcssError {
    #[error("unterminated rule block in TCSS")]
    UnterminatedBlock,
    #[error("invalid color value '{0}'")]
    InvalidColor(String),
    #[error("unknown TCSS variable '${0}'")]
    UnknownVariable(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declarations {
    pub color: Option<Color>,
    pub background: Option<Color>,
    pub modifiers: Option<Modifier>,
    pub border_type: Option<BorderType>,
    pub border_color: Option<Color>,
}

impl Declarations {
    pub fn merge_from(&mut self, other: &Self) {
        if other.color.is_some() {
            self.color = other.color;
        }
        if other.background.is_some() {
            self.background = other.background;
        }
        if other.modifiers.is_some() {
            self.modifiers = other.modifiers;
        }
        if other.border_type.is_some() {
            self.border_type = other.border_type;
        }
        if other.border_color.is_some() {
            self.border_color = other.border_color;
        }
    }
}

#[derive(Debug, Clone)]
pub struct Rule {
    pub selectors: Vec<String>,
    pub decls: Declarations,
}

#[derive(Debug, Clone)]
pub struct Stylesheet {
    pub variables: HashMap<String, String>,
    pub rules: Vec<Rule>,
}

impl Stylesheet {
    pub fn parse(input: &str) -> Result<Self, TcssError> {
        let stripped = strip_comments(input);
        let mut variables: HashMap<String, String> = HashMap::new();
        let mut rules: Vec<Rule> = Vec::new();

        let bytes = stripped.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }

            if bytes[i] == b'$' {
                // Variable declaration: $name: value;
                let start = i + 1;
                while i < bytes.len() && bytes[i] != b';' && bytes[i] != b'\n' {
                    i += 1;
                }
                let line = &stripped[start..i];
                if i < bytes.len() && bytes[i] == b';' {
                    i += 1;
                }
                if let Some((name, raw_val)) = line.split_once(':') {
                    let key = name.trim().to_string();
                    let val = raw_val.trim().to_string();
                    if !key.is_empty() && !val.is_empty() {
                        variables.insert(key, val);
                    }
                }
                continue;
            }

            // Rule block: selector1, selector2 { prop: val; ... }
            let sel_start = i;
            while i < bytes.len() && bytes[i] != b'{' {
                i += 1;
            }
            if i >= bytes.len() {
                // Trailing whitespace or incomplete statement
                break;
            }
            let sel_text = stripped[sel_start..i].trim();
            i += 1; // skip '{'

            let body_start = i;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'{' {
                    depth += 1;
                } else if bytes[i] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            if depth != 0 {
                return Err(TcssError::UnterminatedBlock);
            }
            let body_text = &stripped[body_start..i];
            i += 1; // skip '}'

            let selectors: Vec<String> = sel_text
                .split(',')
                .map(normalize_selector)
                .filter(|s| !s.is_empty())
                .collect();
            if selectors.is_empty() {
                continue;
            }

            let decls = parse_declarations(body_text, &variables)?;
            rules.push(Rule { selectors, decls });
        }

        Ok(Self { variables, rules })
    }

    pub fn resolve_var_color(&self, name: &str) -> Option<Color> {
        let raw = self.variables.get(name)?;
        let resolved = resolve_value(raw, &self.variables).ok()?;
        parse_color(&resolved).ok()
    }

    /// Merges all rules whose selector matches any of `candidates`, in order.
    pub fn resolve_style(&self, candidates: &[&str]) -> Declarations {
        let normalized: Vec<String> = candidates.iter().map(|s| normalize_selector(s)).collect();
        let mut out = Declarations::default();
        for rule in &self.rules {
            let matched = rule
                .selectors
                .iter()
                .any(|sel| normalized.iter().any(|cand| cand == sel));
            if matched {
                out.merge_from(&rule.decls);
            }
        }
        out
    }
}

fn strip_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(inner) = chars.next() {
                if inner == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn normalize_selector(raw: &str) -> String {
    let mut parts = Vec::new();
    for token in raw.split_whitespace() {
        if token == ">" {
            parts.push(">".to_string());
        } else {
            parts.push(token.to_string());
        }
    }
    parts.join(" ")
}

fn parse_declarations(
    body: &str,
    vars: &HashMap<String, String>,
) -> Result<Declarations, TcssError> {
    let mut decls = Declarations::default();
    for stmt in body.split(';') {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((prop, val)) = trimmed.split_once(':') else {
            continue;
        };
        let prop = prop.trim().to_ascii_lowercase();
        let val = resolve_value(val.trim(), vars)?;

        match prop.as_str() {
            "color" => {
                decls.color = Some(parse_color(&val)?);
            }
            "background" => {
                // Support optional opacity suffix like "$background 80%" by taking first token.
                let first = val.split_whitespace().next().unwrap_or("");
                decls.background = Some(parse_color(first)?);
            }
            "text-style" => {
                decls.modifiers = Some(parse_modifiers(&val));
            }
            "border" => {
                let mut tokens = val.split_whitespace();
                if let Some(kind) = tokens.next() {
                    decls.border_type = parse_border_type(kind);
                }
                if let Some(color_tok) = tokens.next() {
                    decls.border_color = Some(parse_color(color_tok)?);
                }
            }
            _ => {
                // Unknown Textual layout properties are tolerated for .tcss compatibility.
            }
        }
    }
    Ok(decls)
}

fn resolve_value(raw: &str, vars: &HashMap<String, String>) -> Result<String, TcssError> {
    let mut out_tokens = Vec::new();
    for tok in raw.split_whitespace() {
        if let Some(var_name) = tok.strip_prefix('$') {
            let mut current = var_name;
            let mut depth = 0;
            let resolved = loop {
                let Some(val) = vars.get(current) else {
                    return Err(TcssError::UnknownVariable(current.to_string()));
                };
                if let Some(next_var) = val.trim().strip_prefix('$') {
                    depth += 1;
                    if depth > 8 {
                        return Err(TcssError::UnknownVariable(next_var.to_string()));
                    }
                    current = next_var;
                } else {
                    break val.clone();
                }
            };
            out_tokens.push(resolved);
        } else {
            out_tokens.push(tok.to_string());
        }
    }
    Ok(out_tokens.join(" "))
}

pub fn parse_color(raw: &str) -> Result<Color, TcssError> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16)
                    .map_err(|_| TcssError::InvalidColor(s.into()))?;
                let g = u8::from_str_radix(&hex[2..4], 16)
                    .map_err(|_| TcssError::InvalidColor(s.into()))?;
                let b = u8::from_str_radix(&hex[4..6], 16)
                    .map_err(|_| TcssError::InvalidColor(s.into()))?;
                Ok(Color::Rgb(r, g, b))
            }
            3 => {
                let nibble = |i: usize| -> Result<u8, TcssError> {
                    let v = u8::from_str_radix(&hex[i..i + 1], 16)
                        .map_err(|_| TcssError::InvalidColor(s.into()))?;
                    Ok(v * 17)
                };
                Ok(Color::Rgb(nibble(0)?, nibble(1)?, nibble(2)?))
            }
            _ => Err(TcssError::InvalidColor(s.into())),
        };
    }

    if let Some(inner) = s.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() == 3 {
            let r = parts[0]
                .parse::<u8>()
                .map_err(|_| TcssError::InvalidColor(s.into()))?;
            let g = parts[1]
                .parse::<u8>()
                .map_err(|_| TcssError::InvalidColor(s.into()))?;
            let b = parts[2]
                .parse::<u8>()
                .map_err(|_| TcssError::InvalidColor(s.into()))?;
            return Ok(Color::Rgb(r, g, b));
        }
    }

    match s.to_ascii_lowercase().as_str() {
        "black" => Ok(Color::Black),
        "red" => Ok(Color::Red),
        "green" => Ok(Color::Green),
        "yellow" => Ok(Color::Yellow),
        "blue" => Ok(Color::Blue),
        "magenta" => Ok(Color::Magenta),
        "cyan" => Ok(Color::Cyan),
        "white" => Ok(Color::White),
        "gray" | "grey" => Ok(Color::Gray),
        "darkgray" | "darkgrey" => Ok(Color::DarkGray),
        "orange" => Ok(Color::Rgb(255, 122, 0)),
        "transparent" | "reset" | "default" => Ok(Color::Reset),
        _ => Err(TcssError::InvalidColor(s.into())),
    }
}

fn parse_modifiers(raw: &str) -> Modifier {
    let mut m = Modifier::empty();
    for tok in raw.split_whitespace() {
        match tok.to_ascii_lowercase().as_str() {
            "bold" => m |= Modifier::BOLD,
            "dim" => m |= Modifier::DIM,
            "italic" => m |= Modifier::ITALIC,
            "underline" => m |= Modifier::UNDERLINED,
            "reverse" => m |= Modifier::REVERSED,
            "none" => return Modifier::empty(),
            _ => {}
        }
    }
    m
}

fn parse_border_type(kind: &str) -> Option<BorderType> {
    match kind.to_ascii_lowercase().as_str() {
        "solid" | "plain" => Some(BorderType::Plain),
        "round" | "rounded" => Some(BorderType::Rounded),
        "double" => Some(BorderType::Double),
        "heavy" | "thick" => Some(BorderType::Thick),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_variables_comments_and_rules() {
        let css = r#"
            /* header comment */
            $bg: #000000;
            $accent: #FF7A00;
            Screen {
                background: $bg;
                color: $accent;
            }
            Dial > .dial--needle, TopBar #lamp.live {
                color: #F40;
                text-style: bold italic;
                border: double $accent;
            }
        "#;
        let sheet = Stylesheet::parse(css).unwrap();
        assert_eq!(sheet.resolve_var_color("bg"), Some(Color::Rgb(0, 0, 0)));
        let needle = sheet.resolve_style(&["Dial > .dial--needle"]);
        assert_eq!(needle.color, Some(Color::Rgb(255, 68, 0)));
        assert_eq!(needle.modifiers, Some(Modifier::BOLD | Modifier::ITALIC));
        assert_eq!(needle.border_type, Some(BorderType::Double));
        assert_eq!(needle.border_color, Some(Color::Rgb(255, 122, 0)));
    }
}
