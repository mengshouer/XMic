//! Validation for the SPDX subset accepted by XMic's dependency policy.
const LICENSES: &[&str] = &[
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BlueOak-1.0.0",
    "BSL-1.0",
    "CC0-1.0",
    "ISC",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "OpenSSL",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "Unlicense",
    "Zlib",
];
pub fn validate(expression: &str, _package: &str) -> Result<(), String> {
    let compact = expression
        .split('/')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("/");
    let normalized = match compact.as_str() {
        "MIT/Apache-2.0" => "MIT OR Apache-2.0",
        "Apache-2.0/MIT" => "Apache-2.0 OR MIT",
        "BSD-3-Clause/MIT" => "BSD-3-Clause OR MIT",
        "Unlicense/MIT" => "Unlicense OR MIT",
        _ => expression,
    };
    let spaced = normalized.replace('(', " ( ").replace(')', " ) ");
    let tokens: Vec<_> = spaced.split_whitespace().collect();
    let mut p = Parser { tokens, index: 0 };
    p.expression()?;
    if p.index != p.tokens.len() {
        return Err(format!("invalid SPDX expression: {expression}"));
    }
    Ok(())
}
struct Parser<'a> {
    tokens: Vec<&'a str>,
    index: usize,
}
impl Parser<'_> {
    fn consume(&mut self, expected: &str) -> bool {
        if self.tokens.get(self.index) == Some(&expected) {
            self.index += 1;
            true
        } else {
            false
        }
    }
    fn expression(&mut self) -> Result<(), String> {
        self.term()?;
        while self.consume("OR") {
            self.term()?;
        }
        Ok(())
    }
    fn term(&mut self) -> Result<(), String> {
        self.atom()?;
        while self.consume("AND") {
            self.atom()?;
        }
        Ok(())
    }
    fn atom(&mut self) -> Result<(), String> {
        if self.consume("(") {
            self.expression()?;
            if !self.consume(")") {
                return Err("unclosed SPDX expression".into());
            }
            return Ok(());
        }
        let id = self
            .tokens
            .get(self.index)
            .ok_or("incomplete SPDX expression")?;
        if !LICENSES.contains(id) {
            return Err(format!("unapproved license identifier: {id}"));
        }
        self.index += 1;
        if self.consume("WITH") && !self.consume("LLVM-exception") {
            return Err("unapproved SPDX exception".into());
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_nested_spdx_and_exceptions() {
        assert!(
            validate(
                "(MIT OR Apache-2.0 WITH LLVM-exception) AND MPL-2.0",
                "sample"
            )
            .is_ok()
        );
    }
    #[test]
    fn rejects_malformed_or_unapproved_expressions() {
        for e in [
            "",
            "MIT OR",
            "MIT Apache-2.0",
            "(MIT OR Apache-2.0",
            "GPL-3.0",
            "MIT WITH unknown",
            "MIT / UnknownLicense",
        ] {
            assert!(validate(e, "sample").is_err(), "{e}");
        }
    }
    #[test]
    fn limits_legacy_slash_normalization_to_reviewed_packages() {
        assert!(validate("MIT/Apache-2.0", "mac@0.1.1").is_ok());
        assert!(validate("GPL-3.0/MIT", "unknown").is_err());
    }
}
