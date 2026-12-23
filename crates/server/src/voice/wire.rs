//! The protobuf wire format, as far as LiveKit's messages need it.

/// A protobuf message as its fields in wire order: (number, wire type, raw
/// value bytes). Varints keep their decoded value in `varint`.
#[derive(Clone, Debug, Default)]
pub struct Fields(pub Vec<Field>);

#[derive(Clone, Debug)]
pub struct Field {
    pub number: u64,
    pub wire: u8,
    pub varint: u64,
    pub bytes: Vec<u8>,
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn get_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*i)?;
        *i += 1;
        v |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

impl Fields {
    pub fn decode(b: &[u8]) -> Option<Fields> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let key = get_varint(b, &mut i)?;
            let (number, wire) = (key >> 3, (key & 7) as u8);
            let mut f = Field {
                number,
                wire,
                varint: 0,
                bytes: Vec::new(),
            };
            match wire {
                0 => f.varint = get_varint(b, &mut i)?,
                1 => {
                    f.bytes = b.get(i..i + 8)?.to_vec();
                    i += 8;
                }
                2 => {
                    let n = get_varint(b, &mut i)? as usize;
                    f.bytes = b.get(i..i.checked_add(n)?)?.to_vec();
                    i += n;
                }
                5 => {
                    f.bytes = b.get(i..i + 4)?.to_vec();
                    i += 4;
                }
                _ => return None,
            }
            out.push(f);
        }
        Some(Fields(out))
    }

    /// proto.Marshal: known fields in number order.
    pub fn encode(&self) -> Vec<u8> {
        let mut fields = self.0.clone();
        fields.sort_by_key(|f| f.number);
        let mut out = Vec::new();
        for f in &fields {
            put_varint(&mut out, (f.number << 3) | u64::from(f.wire));
            match f.wire {
                0 => put_varint(&mut out, f.varint),
                2 => {
                    put_varint(&mut out, f.bytes.len() as u64);
                    out.extend_from_slice(&f.bytes);
                }
                _ => out.extend_from_slice(&f.bytes),
            }
        }
        out
    }

    pub fn string(&self, number: u64) -> String {
        self.0
            .iter()
            .rev()
            .find(|f| f.number == number && f.wire == 2)
            .map(|f| String::from_utf8_lossy(&f.bytes).into_owned())
            .unwrap_or_default()
    }

    pub fn varint(&self, number: u64) -> u64 {
        self.0
            .iter()
            .rev()
            .find(|f| f.number == number && f.wire == 0)
            .map(|f| f.varint)
            .unwrap_or(0)
    }

    pub fn messages(&self, number: u64) -> Vec<Fields> {
        self.0
            .iter()
            .filter(|f| f.number == number && f.wire == 2)
            .filter_map(|f| Fields::decode(&f.bytes))
            .collect()
    }

    pub fn message(&self, number: u64) -> Option<Fields> {
        self.0
            .iter()
            .rev()
            .find(|f| f.number == number && f.wire == 2)
            .and_then(|f| Fields::decode(&f.bytes))
    }

    pub fn remove(&mut self, number: u64) {
        self.0.retain(|f| f.number != number);
    }

    pub fn set_str(&mut self, number: u64, s: &str) {
        self.remove(number);
        if !s.is_empty() {
            self.0.push(Field {
                number,
                wire: 2,
                varint: 0,
                bytes: s.as_bytes().to_vec(),
            });
        }
    }

    pub fn set_bool(&mut self, number: u64, b: bool) {
        self.remove(number);
        if b {
            self.0.push(Field {
                number,
                wire: 0,
                varint: 1,
                bytes: Vec::new(),
            });
        }
    }

    pub fn set_message(&mut self, number: u64, m: &Fields) {
        self.remove(number);
        self.0.push(Field {
            number,
            wire: 2,
            varint: 0,
            bytes: m.encode(),
        });
    }

    /// A packed repeated enum (absent when empty).
    pub fn set_packed(&mut self, number: u64, values: &[u64]) {
        self.remove(number);
        if values.is_empty() {
            return;
        }
        let mut bytes = Vec::new();
        for v in values {
            put_varint(&mut bytes, *v);
        }
        self.0.push(Field {
            number,
            wire: 2,
            varint: 0,
            bytes,
        });
    }
}
