//! Streaming, per-pipe token redaction. Prefixes spanning reads are withheld;
//! only sanitized bytes reach the public bounded output buffer.
pub(super) struct Redactor {
    secret: Vec<u8>,
    pending: Vec<u8>,
}
impl Redactor {
    pub fn new(secret: &str) -> Self {
        Self {
            secret: secret.as_bytes().to_vec(),
            pending: vec![],
        }
    }
    pub fn push(&mut self, bytes: &[u8], end: bool) -> Vec<u8> {
        if self.secret.is_empty() {
            return bytes.to_vec();
        }
        self.pending.extend_from_slice(bytes);
        let mut output = vec![];
        let mut index = 0;
        while index < self.pending.len() {
            let remaining = &self.pending[index..];
            if remaining.starts_with(&self.secret) {
                output.extend_from_slice(b"[REDACTED]");
                index += self.secret.len();
            } else if self.secret.starts_with(remaining) {
                if end {
                    output.extend_from_slice(b"[REDACTED]");
                    index = self.pending.len();
                }
                break;
            } else {
                output.push(self.pending[index]);
                index += 1;
            }
        }
        self.pending.drain(..index);
        output
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_tokens_are_redacted_without_delaying_ordinary_output() {
        let mut r = Redactor::new("secret-value");
        assert_eq!(r.push(b"line one\nsec", false), b"line one\n");
        assert_eq!(r.push(b"ret-value\nnext", false), b"[REDACTED]\nnext");
        assert!(r.push(b"", true).is_empty());
        assert_eq!(r.push(b"sec", true), b"[REDACTED]");
    }
}
