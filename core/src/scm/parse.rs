use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sexp {
    Atom(String),
    Str(String),
    List(Vec<Sexp>),
}


pub fn parse_sexp(input: &str) -> Result<Vec<Sexp>, String> {
    let tokens = tokenize(input)?;
    let mut pos = 0;
    let mut out = Vec::new();
    while pos < tokens.len() {
        out.push(read_expr(&tokens, &mut pos)?);
    }
    Ok(out)
}

#[derive(Debug, Clone)]
enum Tok {
    LParen,
    RParen,
    Quote,
    Quasiquote,
    Unquote,
    UnquoteSplicing,
    Atom(String),
    Str(String),
}

fn tokenize(input: &str) -> Result<Vec<Tok>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == ';' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '(' {
            tokens.push(Tok::LParen);
            i += 1;
        } else if c == ')' {
            tokens.push(Tok::RParen);
            i += 1;
        } else if c == '\'' {
            tokens.push(Tok::Quote);
            i += 1;
        } else if c == '`' {
            tokens.push(Tok::Quasiquote);
            i += 1;
        } else if c == ',' {
            if i + 1 < chars.len() && chars[i + 1] == '@' {
                tokens.push(Tok::UnquoteSplicing);
                i += 2;
            } else {
                tokens.push(Tok::Unquote);
                i += 1;
            }
        } else if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        other => s.push(other),
                    }
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            if i >= chars.len() {
                return Err("unterminated string literal in S-expression".into());
            }
            i += 1;
            tokens.push(Tok::Str(s));
        } else {
            let start = i;
            while i < chars.len()
                && !chars[i].is_whitespace()
                && !matches!(chars[i], '(' | ')' | ';' | '\'' | '`' | ',' | '"')
            {
                i += 1;
            }
            tokens.push(Tok::Atom(chars[start..i].iter().collect()));
        }
    }
    Ok(tokens)
}

fn read_expr(tokens: &[Tok], pos: &mut usize) -> Result<Sexp, String> {
    let Some(tok) = tokens.get(*pos) else {
        return Err("unexpected EOF".into());
    };
    *pos += 1;
    match tok {
        Tok::LParen => {
            let mut items = Vec::new();
            while let Some(next) = tokens.get(*pos) {
                if matches!(next, Tok::RParen) {
                    *pos += 1;
                    return Ok(Sexp::List(items));
                }
                items.push(read_expr(tokens, pos)?);
            }
            Err("unclosed '(' in S-expression".into())
        }
        Tok::RParen => Err("unexpected ')'".into()),
        Tok::Quote => Ok(Sexp::List(vec![Sexp::Atom("quote".into()), read_expr(tokens, pos)?])),
        Tok::Quasiquote => Ok(Sexp::List(vec![Sexp::Atom("quasiquote".into()), read_expr(tokens, pos)?])),
        Tok::Unquote => Ok(Sexp::List(vec![Sexp::Atom("unquote".into()), read_expr(tokens, pos)?])),
        Tok::UnquoteSplicing => Ok(Sexp::List(vec![Sexp::Atom("unquote-splicing".into()), read_expr(tokens, pos)?])),
        Tok::Atom(a) => Ok(Sexp::Atom(a.clone())),
        Tok::Str(s) => Ok(Sexp::Str(s.clone())),
    }
}

