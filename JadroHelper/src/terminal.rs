//! What goes to a terminal: a kind, a length as two big-endian bytes, and the data. Kind 0 is keys,
//! kind 1 a new size as two big-endian numbers, rows and columns.

use std::io::{self, Read};

#[derive(Debug, PartialEq)]
pub enum Input {
    Keys(Vec<u8>),
    Size { rows: u16, cols: u16 },
}

pub fn keys(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 3);
    for part in data.chunks(u16::MAX.into()) {
        out.push(0);
        out.extend((part.len() as u16).to_be_bytes());
        out.extend(part);
    }
    out
}

pub fn size(rows: u16, cols: u16) -> Vec<u8> {
    let mut out = vec![1, 0, 4];
    out.extend(rows.to_be_bytes());
    out.extend(cols.to_be_bytes());
    out
}

/// The next one, or `None` at the end. Anything else than these two is an error.
pub fn read(from: &mut impl Read) -> io::Result<Option<Input>> {
    let mut head = [0; 3];
    if from.read(&mut head[..1])? == 0 {
        return Ok(None);
    }
    from.read_exact(&mut head[1..])?;
    let mut data = vec![0; u16::from_be_bytes([head[1], head[2]]).into()];
    from.read_exact(&mut data)?;
    match (head[0], &data[..]) {
        (0, _) => Ok(Some(Input::Keys(data))),
        (1, [a, b, c, d]) => Ok(Some(Input::Size {
            rows: u16::from_be_bytes([*a, *b]),
            cols: u16::from_be_bytes([*c, *d]),
        })),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read() {
        let long = vec![7; 70_000];
        let mut data = keys(b"ls\n");
        data.extend(size(40, 120));
        data.extend(keys(&long));
        let mut from = &data[..];
        assert_eq!(
            read(&mut from).unwrap(),
            Some(Input::Keys(b"ls\n".to_vec()))
        );
        let size = Input::Size {
            rows: 40,
            cols: 120,
        };
        assert_eq!(read(&mut from).unwrap(), Some(size));
        let mut rest = Vec::new();
        while let Some(Input::Keys(part)) = read(&mut from).unwrap() {
            rest.extend(part);
        }
        assert_eq!(rest, long);
    }

    #[test]
    fn nonsense_and_cut_off_input_are_errors() {
        assert!(read(&mut &[2, 0, 0][..]).is_err());
        assert!(read(&mut &[1, 0, 1, 9][..]).is_err());
        assert!(read(&mut &[0, 0, 9, 1][..]).is_err());
        assert!(read(&mut &[][..]).unwrap().is_none());
    }
}
