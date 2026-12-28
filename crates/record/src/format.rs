//! The recording file: turning exchanges into bytes and back. The layout is
//! described in `FORMAT.md`. Keep the two the same.

use crate::Exchange;
use crate::checksum::crc32c;
use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use unblame_http::{MAX_BODY, MAX_HEADERS, MAX_LINE, Request, Response};

/// The version of the file format that this crate writes. It reads this one
/// and every one before it.
pub const VERSION: u32 = 2;

/// The first bytes of every recording.
const MAGIC: &[u8; 8] = b"UNBLAME\n";

/// The size of what comes before each payload: its length and two checksums.
const RECORD_HEAD: usize = 12;

const MIB: usize = 1024 * 1024;

/// The largest payload in version 2.
const MAX_PAYLOAD: usize = 40 * MIB;

/// The largest payload in version 1.
const MAX_PAYLOAD_1: usize = 8 * MIB;

/// The largest exchange payload that the limits of `unblame_http` let
/// through, without the name of the service: the kind, start and end, the
/// method and the path from one line, and then for the request and the
/// reply their headers and body. A header line holds a name and a value, and
/// each gets a 4-byte length here.
const LARGEST_EXCHANGE: usize = 1
    + 8
    + 8
    + (4 + 4 + MAX_LINE)
    + 2 * (4 + MAX_HEADERS * (4 + 4 + MAX_LINE))
    + 2 * (4 + MAX_BODY)
    + 1
    + 2;

// What is left is for the name of the service. 1 MiB is far more than any
// name needs.
const _: () = assert!(LARGEST_EXCHANGE + 4 + MIB <= MAX_PAYLOAD);

/// The largest payload in a file of this version, or `None` for a version
/// this crate cannot read.
fn max_payload(version: u32) -> Option<usize> {
    match version {
        1 => Some(MAX_PAYLOAD_1),
        VERSION => Some(MAX_PAYLOAD),
        _ => None,
    }
}

// The kinds of record.
const EXCHANGE: u8 = 1;
const END: u8 = 2;

// The kinds of reply.
const NO_REPLY: u8 = 0;
const RESPONSE: u8 = 1;

/// Why a recording could not be read to its end.
#[derive(Debug)]
pub enum Problem {
    /// The system could not open or read the file.
    Io(io::Error),
    /// The file does not start like a recording.
    NotARecording,
    /// The file uses a version of the format that this crate cannot read.
    UnknownVersion(u32),
    /// The file stops too early. The recorder was stopped before it finished,
    /// or the end of the file was lost.
    CutOff,
    /// A record is not what was written.
    Damaged {
        /// Where the record starts, in bytes from the start of the file.
        offset: u64,
    },
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The error from [`load`]. It keeps what could still be read.
#[derive(Debug)]
pub struct LoadError {
    /// What is wrong with the file.
    pub problem: Problem,
    /// The exchanges before the problem, in the order the requests arrived.
    /// Each of them is complete and has passed its checks.
    pub complete: Vec<Exchange>,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.complete.len();
        match &self.problem {
            Problem::Io(error) => write!(f, "could not read the recording: {error}"),
            Problem::NotARecording => f.write_str("the file is not an unblame recording"),
            Problem::UnknownVersion(version) => write!(
                f,
                "the recording has format version {version}, and only versions 1 to {VERSION} can be read"
            ),
            Problem::CutOff => write!(
                f,
                "the recording is cut off (complete exchanges before that: {count})"
            ),
            Problem::Damaged { offset } => write!(
                f,
                "the recording is damaged at byte {offset} (complete exchanges before that: {count})"
            ),
        }
    }
}

impl Error for LoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.problem {
            Problem::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// Reads a recording. The exchanges are in the order the requests arrived.
///
/// # Errors
///
/// Returns an error if the file cannot be read, is not a recording, or is cut
/// off or damaged. The error holds every exchange before the problem.
pub fn load(path: &Path) -> Result<Vec<Exchange>, LoadError> {
    match File::open(path) {
        Ok(file) => read(&mut BufReader::new(file)),
        Err(error) => Err(LoadError {
            problem: Problem::Io(error),
            complete: Vec::new(),
        }),
    }
}

fn read(reader: &mut impl Read) -> Result<Vec<Exchange>, LoadError> {
    let mut exchanges = Vec::new();
    let result = read_records(reader, &mut exchanges);
    // The file has them in the order they were written, which is after the
    // reply. An inner call ends first, so it comes before the outer one.
    exchanges.sort_by_key(|exchange| exchange.start);
    match result {
        Ok(()) => Ok(exchanges),
        Err(problem) => Err(LoadError {
            problem,
            complete: exchanges,
        }),
    }
}

/// Reads the file up to its end record. Adds each exchange to `exchanges`, so
/// the ones before a problem are kept.
fn read_records(reader: &mut impl Read, exchanges: &mut Vec<Exchange>) -> Result<(), Problem> {
    let magic = read_up_to(reader, MAGIC.len())?;
    if !MAGIC.starts_with(&magic) {
        return Err(Problem::NotARecording);
    }
    if magic.len() < MAGIC.len() {
        return Err(Problem::CutOff);
    }
    let version = u32::from_le_bytes(read_array(reader)?);
    let max_payload = max_payload(version).ok_or(Problem::UnknownVersion(version))?;

    let mut offset = file_header().len() as u64;
    loop {
        let damaged = || Problem::Damaged { offset };
        let length: [u8; 4] = read_array(reader)?;
        let payload_crc: [u8; 4] = read_array(reader)?;
        let head_crc: [u8; 4] = read_array(reader)?;
        // The length has its own check. Otherwise a damaged length could
        // point past the end of the file and look like a cut-off file.
        if crc32c(&[length, payload_crc].concat()) != u32::from_le_bytes(head_crc) {
            return Err(damaged());
        }
        let length = usize::try_from(u32::from_le_bytes(length)).map_err(|_| damaged())?;
        if length > max_payload {
            return Err(damaged());
        }
        let payload = read_up_to(reader, length)?;
        if payload.len() < length {
            return Err(Problem::CutOff);
        }
        if crc32c(&payload) != u32::from_le_bytes(payload_crc) {
            return Err(damaged());
        }
        match decode(&payload).ok_or_else(damaged)? {
            Record::Exchange(exchange) => exchanges.push(exchange),
            Record::End(count) => {
                let at_the_end = read_up_to(reader, 1)?.is_empty();
                return if count == exchanges.len() as u64 && at_the_end {
                    Ok(())
                } else {
                    Err(damaged())
                };
            }
        }
        offset += (RECORD_HEAD + length) as u64;
    }
}

/// Reads this many bytes, or fewer if the file ends first.
fn read_up_to(reader: &mut impl Read, length: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(length as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_array<const N: usize>(reader: &mut impl Read) -> Result<[u8; N], Problem> {
    let bytes = read_up_to(reader, N)?;
    bytes.try_into().map_err(|_| Problem::CutOff)
}

/// The start of every recording.
pub fn file_header() -> Vec<u8> {
    [&MAGIC[..], &VERSION.to_le_bytes()].concat()
}

/// The record for one exchange.
pub fn exchange_record(exchange: &Exchange) -> io::Result<Vec<u8>> {
    // Set aside the exact size, so a large exchange is never moved to a
    // larger buffer while it is written.
    let mut payload = Vec::with_capacity(RECORD_HEAD + exchange_size(exchange));
    payload.extend(empty_record());
    payload.push(EXCHANGE);
    payload.extend(exchange.start.to_le_bytes());
    payload.extend(exchange.end.to_le_bytes());
    put_bytes(&mut payload, exchange.service.as_bytes())?;
    put_bytes(&mut payload, exchange.request.method.as_bytes())?;
    put_bytes(&mut payload, exchange.request.path.as_bytes())?;
    put_headers(&mut payload, &exchange.request.headers)?;
    put_bytes(&mut payload, &exchange.request.body)?;
    match &exchange.reply {
        Ok(response) => {
            payload.push(RESPONSE);
            payload.extend(response.status.to_le_bytes());
            put_headers(&mut payload, &response.headers)?;
            put_bytes(&mut payload, &response.body)?;
        }
        Err(reason) => {
            payload.push(NO_REPLY);
            put_bytes(&mut payload, reason.as_bytes())?;
        }
    }
    seal(payload)
}

/// The last record. It holds the number of exchanges in the file.
pub fn end_record(count: u64) -> io::Result<Vec<u8>> {
    let mut payload = empty_record();
    payload.push(END);
    payload.extend(count.to_le_bytes());
    seal(payload)
}

/// The size of the payload that [`exchange_record`] writes for `exchange`.
fn exchange_size(exchange: &Exchange) -> usize {
    let headers = |headers: &[(String, String)]| {
        4 + headers
            .iter()
            .map(|(name, value)| 4 + name.len() + 4 + value.len())
            .sum::<usize>()
    };
    let request = &exchange.request;
    let reply = match &exchange.reply {
        Ok(response) => 2 + headers(&response.headers) + 4 + response.body.len(),
        Err(reason) => 4 + reason.len(),
    };
    1 + 8
        + 8
        + (4 + exchange.service.len())
        + (4 + request.method.len())
        + (4 + request.path.len())
        + headers(&request.headers)
        + (4 + request.body.len())
        + 1
        + reply
}

/// Room for the head of a record. The payload is written after it, so a
/// large payload is not copied again to put the head in front.
fn empty_record() -> Vec<u8> {
    vec![0; RECORD_HEAD]
}

/// Fills in the head of a record from [`empty_record`]: the length of the
/// payload and the two checksums.
fn seal(mut record: Vec<u8>) -> io::Result<Vec<u8>> {
    let payload = &record[RECORD_HEAD..];
    if payload.len() > MAX_PAYLOAD {
        return Err(too_large());
    }
    let length = size(payload.len())?;
    let payload_crc = crc32c(payload).to_le_bytes();
    record[..4].copy_from_slice(&length);
    record[4..8].copy_from_slice(&payload_crc);
    let head_crc = crc32c(&record[..8]).to_le_bytes();
    record[8..RECORD_HEAD].copy_from_slice(&head_crc);
    Ok(record)
}

/// The record for a payload that is already complete.
#[cfg(test)]
fn record(payload: &[u8]) -> io::Result<Vec<u8>> {
    seal([&empty_record(), payload].concat())
}

fn put_bytes(payload: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    payload.extend(size(bytes.len())?);
    payload.extend(bytes);
    Ok(())
}

fn put_headers(payload: &mut Vec<u8>, headers: &[(String, String)]) -> io::Result<()> {
    payload.extend(size(headers.len())?);
    for (name, value) in headers {
        put_bytes(payload, name.as_bytes())?;
        put_bytes(payload, value.as_bytes())?;
    }
    Ok(())
}

fn size(length: usize) -> io::Result<[u8; 4]> {
    u32::try_from(length)
        .map(u32::to_le_bytes)
        .map_err(|_| too_large())
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the exchange is too large to record",
    )
}

enum Record {
    Exchange(Exchange),
    End(u64),
}

/// Reads one payload. `None` if it does not follow the format, or if
/// anything is left over.
fn decode(payload: &[u8]) -> Option<Record> {
    let mut fields = Fields(payload);
    let record = match fields.array()? {
        [EXCHANGE] => Record::Exchange(fields.exchange()?),
        [END] => Record::End(u64::from_le_bytes(fields.array()?)),
        _ => return None,
    };
    fields.0.is_empty().then_some(record)
}

/// The part of a payload that is not read yet.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (array, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*array)
    }

    fn size(&mut self) -> Option<usize> {
        usize::try_from(u32::from_le_bytes(self.array()?)).ok()
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let length = self.size()?;
        let (bytes, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(bytes.to_vec())
    }

    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }

    fn headers(&mut self) -> Option<Vec<(String, String)>> {
        (0..self.size()?)
            .map(|_| Some((self.text()?, self.text()?)))
            .collect()
    }

    /// Rust runs the calls below from top to bottom, so they must stay in the
    /// order of the fields in the file.
    fn exchange(&mut self) -> Option<Exchange> {
        Some(Exchange {
            start: u64::from_le_bytes(self.array()?),
            end: u64::from_le_bytes(self.array()?),
            service: self.text()?,
            request: Request {
                method: self.text()?,
                path: self.text()?,
                headers: self.headers()?,
                body: self.bytes()?,
            },
            reply: match self.array()? {
                [RESPONSE] => Ok(Response {
                    status: u16::from_le_bytes(self.array()?),
                    headers: self.headers()?,
                    body: self.bytes()?,
                }),
                [NO_REPLY] => Err(self.text()?),
                _ => return None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A call to the shop, and the call to stock that it made, in the order
    /// the requests arrived.
    fn exchanges() -> [Exchange; 2] {
        let shop = Exchange {
            service: "shop".to_owned(),
            start: 0,
            end: 3,
            request: Request::post("/order", [0, 255, b'\n']).with_header("X-Order-Id", "7"),
            reply: Ok(Response::new(502, "order failed").with_header("note", "é")),
        };
        let stock = Exchange {
            service: "stock".to_owned(),
            start: 1,
            end: 2,
            request: Request::new("GET", "/count"),
            reply: Err("connection refused".to_owned()),
        };
        [shop, stock]
    }

    /// The file for [`exchanges`]. The inner call ended first, so it is first.
    fn file() -> Vec<u8> {
        let [shop, stock] = exchanges();
        [
            file_header(),
            exchange_record(&stock).unwrap(),
            exchange_record(&shop).unwrap(),
            end_record(2).unwrap(),
        ]
        .concat()
    }

    fn error(bytes: &[u8]) -> LoadError {
        read(&mut &bytes[..]).expect_err("the file must be refused")
    }

    #[test]
    fn a_recording_is_the_same_after_writing_and_reading() {
        assert_eq!(read(&mut &file()[..]).unwrap(), exchanges());
        let empty = [file_header(), end_record(0).unwrap()].concat();
        assert_eq!(read(&mut &empty[..]).unwrap(), []);
    }

    /// Compares with the example in `FORMAT.md`. If this fails,
    /// the format has changed and old files can no longer be read, so it
    /// needs a new version number.
    #[test]
    fn the_bytes_match_the_documented_example() {
        let exchange = Exchange {
            service: "stock".to_owned(),
            start: 0,
            end: 1,
            request: Request::post("/reserve", "a=1").with_header("x-order-id", "7"),
            reply: Ok(Response::new(200, "ok")),
        };
        let bytes = [
            file_header(),
            exchange_record(&exchange).unwrap(),
            end_record(1).unwrap(),
        ]
        .concat();

        // Each line of the example is bytes in hex, two spaces and a note.
        let document = include_str!("../FORMAT.md");
        let (_, example) = document.split_once("```text\n").unwrap();
        let (example, _) = example.split_once("```").unwrap();
        let documented: Vec<u8> = example
            .lines()
            .flat_map(|line| line.split_once("  ").unwrap().0.split(' '))
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();
        assert_eq!(bytes, documented);
    }

    #[test]
    fn a_file_cut_at_any_byte_keeps_the_complete_exchanges() {
        let file = file();
        let [shop, stock] = exchanges();
        let first = file_header().len() + exchange_record(&stock).unwrap().len();
        let second = first + exchange_record(&shop).unwrap().len();
        for length in 0..file.len() {
            let error = error(&file[..length]);
            assert!(matches!(error.problem, Problem::CutOff), "{length}");
            let expected = if length >= second {
                vec![shop.clone(), stock.clone()]
            } else if length >= first {
                vec![stock.clone()]
            } else {
                vec![]
            };
            assert_eq!(error.complete, expected, "{length}");
        }
        assert_eq!(
            error(&file[..second]).to_string(),
            "the recording is cut off (complete exchanges before that: 2)"
        );
    }

    #[test]
    fn every_changed_bit_is_found() {
        let mut file = file();
        for index in 0..file.len() {
            for bit in 0..8 {
                file[index] ^= 1 << bit;
                let problem = error(&file).problem;
                let found = match index {
                    0..8 => matches!(problem, Problem::NotARecording),
                    8..12 => matches!(problem, Problem::UnknownVersion(_)),
                    _ => matches!(problem, Problem::Damaged { .. }),
                };
                assert!(found, "byte {index}, bit {bit}: {problem:?}");
                file[index] ^= 1 << bit;
            }
        }
    }

    /// The checksums in these files are correct, so only the other checks can
    /// find what is wrong.
    #[test]
    fn records_that_do_not_follow_the_format_are_refused() {
        let good = exchange_record(&exchanges()[1]).unwrap();
        let end = |count| end_record(count).unwrap();
        let with = |change: fn(&mut Vec<u8>)| {
            let mut payload = good[RECORD_HEAD..].to_vec();
            change(&mut payload);
            record(&payload).unwrap()
        };
        // The name of the service starts at byte 21, after its length.
        for (name, records) in [
            ("wrong count", [good.clone(), end(2)].concat()),
            ("data after the end", [end(0), vec![0]].concat()),
            ("unknown kind", with(|payload| payload[0] = 3)),
            ("too long", with(|payload| payload.push(0))),
            ("too short", with(|payload| payload.truncate(40))),
            ("empty", with(Vec::clear)),
            ("name is not UTF-8", with(|payload| payload[21] = 0xFF)),
            ("huge name", with(|payload| payload[20] = 0xFF)),
        ] {
            let error = error(&[file_header(), records].concat());
            let damaged = matches!(error.problem, Problem::Damaged { .. });
            assert!(damaged, "{name}: {error:?}");
        }
        assert!(record(&vec![0; MAX_PAYLOAD + 1]).is_err());
    }

    /// A file with this version in its head and these records.
    fn file_of_version(version: u32, records: &[Vec<u8>]) -> Vec<u8> {
        [&MAGIC[..], &version.to_le_bytes(), &records.concat()].concat()
    }

    fn with_body(size: usize) -> Exchange {
        Exchange {
            request: Request::post("/upload", vec![7; size]),
            ..exchanges()[0].clone()
        }
    }

    #[test]
    fn a_version_1_file_still_loads() {
        let [shop, stock] = exchanges();
        let records = [
            exchange_record(&stock).unwrap(),
            exchange_record(&shop).unwrap(),
            end_record(2).unwrap(),
        ];
        assert_eq!(
            read(&mut &file_of_version(1, &records)[..]).unwrap(),
            exchanges()
        );
        assert_eq!(file_of_version(2, &records), file());
    }

    /// A payload over 8 MiB was damage in version 1, and still is in a
    /// version 1 file.
    #[test]
    fn the_largest_payload_depends_on_the_version() {
        let large = with_body(9 * MIB);
        let records = [exchange_record(&large).unwrap(), end_record(1).unwrap()];
        assert!(records[0].len() > RECORD_HEAD + MAX_PAYLOAD_1);
        let file = file_of_version(2, &records);
        assert_eq!(read(&mut &file[..]).unwrap(), [large]);
        let error = error(&file_of_version(1, &records));
        assert!(
            matches!(error.problem, Problem::Damaged { offset: 12 }),
            "{error:?}"
        );
    }

    #[test]
    fn an_unknown_version_is_refused() {
        for version in [0, 3, u32::MAX] {
            let error = error(&file_of_version(version, &[end_record(0).unwrap()]));
            assert!(matches!(error.problem, Problem::UnknownVersion(v) if v == version));
            assert_eq!(
                error.to_string(),
                format!(
                    "the recording has format version {version}, and only versions 1 to 2 can be read"
                )
            );
        }
    }

    #[test]
    fn the_size_of_a_record_is_known_in_advance() {
        let [shop, stock] = exchanges();
        for exchange in [shop, stock, with_body(3)] {
            let record = exchange_record(&exchange).unwrap();
            assert_eq!(record.len(), RECORD_HEAD + exchange_size(&exchange));
            assert_eq!(record.capacity(), record.len());
        }
    }

    /// The largest request and reply the HTTP library lets through: 100
    /// header lines of 8 KiB each and a body of 16 MiB. They fit in one
    /// record, within [`LARGEST_EXCHANGE`].
    #[test]
    fn the_largest_exchange_fits_in_a_record() {
        // `name: value` and the line ending, 8 KiB in all.
        let value = "v".repeat(MAX_LINE - "a: \r\n".len());
        let headers: Vec<_> = (0..MAX_HEADERS)
            .map(|_| ("a".to_owned(), value.clone()))
            .collect();
        // `METHOD PATH HTTP/1.1` and the line ending, 8 KiB in all.
        let path = format!("/{}", "p".repeat(MAX_LINE - "POST / HTTP/1.1\r\n".len()));
        let mut request = Request::post(&path, vec![1; MAX_BODY]);
        request.headers.clone_from(&headers);
        let mut response = Response::new(200, vec![2; MAX_BODY]);
        response.headers = headers;
        let exchange = Exchange {
            service: "shop".to_owned(),
            start: 0,
            end: 1,
            request,
            reply: Ok(response),
        };
        let record = exchange_record(&exchange).unwrap();
        let file = file_of_version(2, &[record.clone(), end_record(1).unwrap()]);
        assert!(record.len() - RECORD_HEAD <= LARGEST_EXCHANGE + 4 + "shop".len());
        assert_eq!(read(&mut &file[..]).unwrap(), [exchange]);
    }

    #[test]
    fn other_files_are_not_recordings() {
        for bytes in [&b"hello"[..], b"UNBLAME 1", b"\0"] {
            assert!(matches!(error(bytes).problem, Problem::NotARecording));
        }
        let missing = load(Path::new("/does/not/exist")).unwrap_err();
        assert!(matches!(missing.problem, Problem::Io(_)));
    }
}
