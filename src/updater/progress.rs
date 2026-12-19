use std::io::{self, Read};

/// UI feedback only. An artifact is ready exclusively after verified storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferProgress {
    Percent(u8),
    Verifying,
}

pub(super) struct ProgressReader<R, F> {
    reader: R,
    expected: u64,
    received: u64,
    last: TransferProgress,
    report: F,
}

impl<R, F> ProgressReader<R, F> {
    pub(super) fn new(reader: R, expected: u64, report: F) -> Self {
        Self {
            reader,
            expected,
            received: 0,
            last: TransferProgress::Percent(0),
            report,
        }
    }
}

impl<R: Read, F: FnMut(TransferProgress)> Read for ProgressReader<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.reader.read(buf)?;
        if buf.is_empty() || self.expected == 0 {
            return Ok(n);
        }
        self.received = self.received.saturating_add(n as u64);
        let next = if n == 0 && self.received == self.expected {
            TransferProgress::Verifying
        } else {
            let percent = (u128::from(self.received) * 100 / u128::from(self.expected)).min(99);
            TransferProgress::Percent(percent as u8)
        };
        if next != self.last {
            self.last = next;
            (self.report)(next);
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_length_drives_percent_and_eof_starts_verification() {
        let mut samples = Vec::new();
        let mut reader = ProgressReader::new(&b"abcdefgh"[..], 8, |p| samples.push(p));
        let mut buf = [0; 3];
        assert_eq!(reader.read(&mut buf).unwrap(), 3);
        assert_eq!(reader.read(&mut buf).unwrap(), 3);
        assert_eq!(reader.read(&mut buf).unwrap(), 2);
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        assert_eq!(
            samples,
            [
                TransferProgress::Percent(37),
                TransferProgress::Percent(75),
                TransferProgress::Percent(99),
                TransferProgress::Verifying
            ]
        );
    }

    #[test]
    fn truncated_or_oversized_body_is_never_shown_as_verifying() {
        for bytes in [&b"abcdefg"[..], &b"abcdefghi"[..]] {
            let mut samples = Vec::new();
            let mut reader = ProgressReader::new(bytes, 8, |p| samples.push(p));
            assert_eq!(
                io::copy(&mut reader, &mut io::sink()).unwrap(),
                bytes.len() as u64
            );
            assert!(!samples.contains(&TransferProgress::Verifying));
        }
    }
}
