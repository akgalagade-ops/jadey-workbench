#[cfg(test)]
use serde_json::Map;
use serde_json::Value;

/// Quote an SQL identifier safely for either MySQL (backticks) or PostgreSQL (double quotes).
pub fn quote_ident(ident: &str, is_mysql: bool) -> String {
    if is_mysql {
        format!("`{}`", ident.replace('`', "``"))
    } else {
        format!("\"{}\"", ident.replace('"', "\"\""))
    }
}

/// Format a JSON value as an SQL literal.
pub fn sql_literal(val: &Value, is_mysql: bool) -> String {
    match val {
        Value::Null => "NULL".to_string(),
        Value::Bool(b) => {
            if is_mysql {
                if *b { "1".to_string() } else { "0".to_string() }
            } else {
                if *b { "TRUE".to_string() } else { "FALSE".to_string() }
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => escape_sql_string(s, is_mysql),
        Value::Array(_) | Value::Object(_) => {
            let json_str = serde_json::to_string(val).unwrap_or_else(|_| "null".to_string());
            escape_sql_string(&json_str, is_mysql)
        }
    }
}

/// Escape a string literal safely for MySQL or PostgreSQL.
pub fn escape_sql_string(s: &str, is_mysql: bool) -> String {
    if is_mysql {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('\'');
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\'' => out.push_str("\\'"),
                '\0' => out.push_str("\\0"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\x1a' => out.push_str("\\Z"),
                other => out.push(other),
            }
        }
        out.push('\'');
        out
    } else {
        let escaped = s.replace('\'', "''");
        if escaped.contains('\0') {
            // PostgreSQL text literals cannot contain raw NUL bytes
            format!("'{}'", escaped.replace('\0', ""))
        } else {
            format!("'{escaped}'")
        }
    }
}

/// Split a multi-statement SQL script into individual statements while respecting
/// string literals, quoted identifiers, line/block comments, and PostgreSQL $$ dollar quotes.
pub fn split_sql_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = sql.chars().collect();
    let len = chars.len();
    let mut i = 0;

    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut dollar_tag: Option<String> = None;

    while i < len {
        let c = chars[i];
        let next = if i + 1 < len { Some(chars[i + 1]) } else { None };

        if in_line_comment {
            current.push(c);
            if c == '\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }

        if in_block_comment {
            current.push(c);
            if c == '*' && next == Some('/') {
                current.push('/');
                in_block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }

        if let Some(ref tag) = dollar_tag.clone() {
            if c == '$' && sql_matches_at(&chars, i, tag) {
                for ch in tag.chars() {
                    current.push(ch);
                }
                i += tag.chars().count();
                dollar_tag = None;
                continue;
            }
            current.push(c);
            i += 1;
            continue;
        }

        if in_single {
            current.push(c);
            if c == '\\' {
                if let Some(escaped) = next {
                    current.push(escaped);
                    i += 2;
                    continue;
                }
            }
            if c == '\'' {
                if next == Some('\'') {
                    current.push('\'');
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }

        if in_double {
            current.push(c);
            if c == '"' {
                if next == Some('"') {
                    current.push('"');
                    i += 2;
                    continue;
                }
                in_double = false;
            }
            i += 1;
            continue;
        }

        if in_backtick {
            current.push(c);
            if c == '`' {
                if next == Some('`') {
                    current.push('`');
                    i += 2;
                    continue;
                }
                in_backtick = false;
            }
            i += 1;
            continue;
        }

        // Comments
        if c == '-' && next == Some('-') {
            in_line_comment = true;
            current.push(c);
            current.push('-');
            i += 2;
            continue;
        }
        if c == '/' && next == Some('*') {
            in_block_comment = true;
            current.push(c);
            current.push('*');
            i += 2;
            continue;
        }

        // Quotes
        if c == '\'' {
            in_single = true;
            current.push(c);
            i += 1;
            continue;
        }
        if c == '"' {
            in_double = true;
            current.push(c);
            i += 1;
            continue;
        }
        if c == '`' {
            in_backtick = true;
            current.push(c);
            i += 1;
            continue;
        }
        if c == '$' {
            if let Some(tag) = extract_dollar_tag(&chars, i) {
                for ch in tag.chars() {
                    current.push(ch);
                }
                i += tag.chars().count();
                dollar_tag = Some(tag);
                continue;
            }
        }

        if c == ';' {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                statements.push(trimmed.to_string());
            }
            current.clear();
            i += 1;
            continue;
        }

        current.push(c);
        i += 1;
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        statements.push(trimmed.to_string());
    }

    statements
}

fn extract_dollar_tag(chars: &[char], start: usize) -> Option<String> {
    if chars.get(start) != Some(&'$') {
        return None;
    }
    let mut i = start + 1;
    while i < chars.len() {
        let c = chars[i];
        if c == '$' {
            let tag: String = chars[start..=i].iter().collect();
            return Some(tag);
        }
        if !(c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        i += 1;
    }
    None
}

fn sql_matches_at(chars: &[char], start: usize, needle: &str) -> bool {
    let needle_chars: Vec<char> = needle.chars().collect();
    if start + needle_chars.len() > chars.len() {
        return false;
    }
    chars[start..start + needle_chars.len()] == needle_chars[..]
}

/// Convert tabular columns + rows to CSV string.
#[cfg(test)]
pub fn rows_to_csv(columns: &[String], rows: &[Vec<Value>]) -> Result<String, String> {
    let mut wtr = csv::Writer::from_writer(Vec::new());
    wtr.write_record(columns)
        .map_err(|e| format!("CSV header write error: {e}"))?;
    for row in rows {
        let record: Vec<String> = row.iter().map(value_to_csv_cell).collect();
        wtr.write_record(&record)
            .map_err(|e| format!("CSV row write error: {e}"))?;
    }
    let bytes = wtr
        .into_inner()
        .map_err(|e| format!("CSV flush error: {e}"))?;
    String::from_utf8(bytes).map_err(|e| format!("CSV UTF-8 error: {e}"))
}

pub fn value_to_csv_cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(v).unwrap_or_default(),
    }
}

/// Parse CSV content into headers + string rows.
pub fn parse_csv(content: &str) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(content.as_bytes());
    let headers: Vec<String> = rdr
        .headers()
        .map_err(|e| format!("Failed to read CSV headers: {e}"))?
        .iter()
        .map(|s| s.to_string())
        .collect();
    if headers.is_empty() {
        return Err("CSV file has no header columns".to_string());
    }
    let mut rows = Vec::new();
    for result in rdr.records() {
        let record = result.map_err(|e| format!("Failed to read CSV row: {e}"))?;
        rows.push(record.iter().map(|s| s.to_string()).collect());
    }
    Ok((headers, rows))
}

/// Parse JSON array, single JSON object, or NDJSON lines into a list of JSON values.
pub fn parse_json_records(content: &str, is_ndjson: bool) -> Result<Vec<Value>, String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if is_ndjson {
        let mut records = Vec::new();
        for (idx, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(line)
                .map_err(|e| format!("Invalid NDJSON on line {}: {e}", idx + 1))?;
            records.push(v);
        }
        return Ok(records);
    }

    let parsed: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("Invalid JSON input: {e}"))?;
    match parsed {
        Value::Array(arr) => Ok(arr),
        other => Ok(vec![other]),
    }
}

/// Convert tabular columns + rows to JSON objects.
#[cfg(test)]
pub fn rows_to_objects(columns: &[String], rows: &[Vec<Value>]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let mut map = Map::new();
            for (idx, col) in columns.iter().enumerate() {
                let val = row.get(idx).cloned().unwrap_or(Value::Null);
                map.insert(col.clone(), val);
            }
            Value::Object(map)
        })
        .collect()
}

/// Percent-encode a username or password for safe inclusion in a URI userinfo component (RFC 3986).
pub fn percent_encode_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(*byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

/// Tokenize a Redis command string, respecting single and double quotes and backslash escapes.
pub fn tokenize_redis_command(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else if c == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else {
                current.push(c);
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(next) = chars.next() {
                    match next {
                        'n' => current.push('\n'),
                        'r' => current.push('\r'),
                        't' => current.push('\t'),
                        other => current.push(other),
                    }
                }
            } else {
                current.push(c);
            }
        } else if c.is_whitespace() {
            if has_token {
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else if c == '\'' {
            in_single = true;
            has_token = true;
        } else if c == '"' {
            in_double = true;
            has_token = true;
        } else {
            current.push(c);
            has_token = true;
        }
    }

    if in_single || in_double {
        return Err("Unterminated quote in Redis command".to_string());
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_sql_statements() {
        let script = r#"
            -- comment; ignored
            CREATE TABLE users (id INT, note TEXT);
            INSERT INTO users VALUES (1, 'hello; world');
            /* block ; comment */
            SELECT 'a''b;c', $$semi;colon$$;
        "#;
        let stmts = split_sql_statements(script);
        assert_eq!(stmts.len(), 3);
        assert!(stmts[0].contains("CREATE TABLE"));
        assert!(stmts[1].contains("'hello; world'"));
        assert!(stmts[2].contains("$$semi;colon$$"));
    }

    #[test]
    fn test_tokenize_redis() {
        let toks = tokenize_redis_command(r#"SET "user:1" "hello \"world\"" EX 60"#).unwrap();
        assert_eq!(toks, vec!["SET", "user:1", "hello \"world\"", "EX", "60"]);
    }

    #[test]
    fn test_escape_sql_string_mysql_and_postgres() {
        let raw = "a'b\\c\nd\re\0f\x1ag";
        assert_eq!(
            escape_sql_string(raw, true),
            "'a\\'b\\\\c\\nd\\re\\0f\\Zg'"
        );
        assert_eq!(
            escape_sql_string("it's\0ok", false),
            "'it''sok'"
        );
    }

    #[test]
    fn test_rows_to_csv_and_objects() {
        let cols = vec!["id".to_string(), "name".to_string()];
        let rows = vec![vec![Value::from(1), Value::from("Alice")]];
        let csv_out = rows_to_csv(&cols, &rows).unwrap();
        assert!(csv_out.contains("id,name"));
        assert!(csv_out.contains("1,Alice"));
        let objs = rows_to_objects(&cols, &rows);
        assert_eq!(objs.len(), 1);
        assert_eq!(objs[0]["name"], "Alice");
    }

    #[test]
    fn test_percent_encode_userinfo() {
        assert_eq!(percent_encode_userinfo("simple_user-1.0~"), "simple_user-1.0~");
        assert_eq!(
            percent_encode_userinfo("p@ss:w/rd?#%20"),
            "p%40ss%3Aw%2Frd%3F%23%2520"
        );
    }
}
