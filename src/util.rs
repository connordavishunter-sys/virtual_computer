//! Small parsing helpers shared by the command line and the terminal interface.

/// Parse a number: decimal, or hex with a 0x prefix (underscores are ignored).
pub fn parse_int(s: &str) -> Result<u64, String> {
    let t = s.trim().replace('_', "");
    let r = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16),
        None => t.parse::<u64>(),
    };
    r.map_err(|_| format!("invalid number '{s}'"))
}

/// Parse a size like `64K`, `16M`, `1G` or a plain byte count.
pub fn parse_bytes(s: &str) -> Result<u64, String> {
    let lower = s.trim().to_ascii_lowercase();
    let t = lower.strip_suffix("ib").or_else(|| lower.strip_suffix('b')).unwrap_or(&lower);
    let (digits, mult) = match t.chars().last() {
        Some('k') => (&t[..t.len() - 1], 1u64 << 10),
        Some('m') => (&t[..t.len() - 1], 1u64 << 20),
        Some('g') => (&t[..t.len() - 1], 1u64 << 30),
        _ => (t, 1),
    };
    let n: u64 = digits.trim().parse().map_err(|_| format!("invalid size '{s}'"))?;
    n.checked_mul(mult).ok_or_else(|| format!("size '{s}' is too large"))
}

/// A RAM size: at least 4096 bytes and small enough for this host.
pub fn parse_ram(s: &str) -> Result<usize, String> {
    let total = parse_bytes(s)?;
    if total < 4096 {
        return Err("RAM must be at least 4096 bytes".to_string());
    }
    usize::try_from(total).map_err(|_| format!("size '{s}' is too large"))
}

/// A size as short text: `16M`, `64K`, `100`.
pub fn format_bytes(n: u64) -> String {
    for (shift, unit) in [(30, "G"), (20, "M"), (10, "K")] {
        if n >= 1 << shift && n.is_multiple_of(1 << shift) {
            return format!("{}{unit}", n >> shift);
        }
    }
    n.to_string()
}
