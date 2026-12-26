//! 充值二维码的纯本地字节编码。使用标准 QR Model 2、M 级纠错，不解析链接、不上传订单内容。
//! 数据先按版本切块和交织，再填入矩阵；渲染层使用四个模块的白色静区。
const BLOCKS: [usize; 40] = [
    1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25,
    26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49,
];
const PARITY: [usize; 40] = [
    10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
];

pub(super) struct Qr {
    pub side: usize,
    pub dark: Vec<bool>,
}

fn codewords(version: usize) -> usize {
    let mut cells = (16 * version + 128) * version + 64;
    if version >= 2 {
        let centers = version / 7 + 2;
        cells -= (25 * centers - 10) * centers - 55;
        if version >= 7 {
            cells -= 36;
        }
    }
    cells / 8
}

fn capacity(version: usize) -> usize {
    codewords(version) - BLOCKS[version - 1] * PARITY[version - 1]
}

fn stream(payload: &[u8], version: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(capacity(version));
    let n = payload.len();
    // 字节模式的模式指示符占四位，字符计数占八或十六位；四位结束符刚好补齐最后一个字节。
    if version <= 9 {
        data.push(0x40 | (n >> 4) as u8);
    } else {
        data.push(0x40 | (n >> 12) as u8);
        data.push((n >> 4) as u8);
    }
    let mut previous = (n as u8) << 4;
    for byte in payload {
        data.push(previous | (byte >> 4));
        previous = byte << 4;
    }
    data.push(previous);
    let mut padding = 0xec;
    while data.len() < capacity(version) {
        data.push(padding);
        padding ^= 0xfd;
    }
    data
}

// QR 规定的 GF(256) 字节乘法，约化多项式为 0x11D。
fn product(mut a: u8, mut b: u8) -> u8 {
    let mut value = 0;
    while b != 0 {
        if b & 1 == 1 {
            value ^= a;
        }
        let carry = a & 0x80 != 0;
        a <<= 1;
        if carry {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    value
}

fn generator(count: usize) -> Vec<u8> {
    let mut polynomial = vec![1u8];
    let mut root = 1;
    for _ in 0..count {
        polynomial.push(0);
        for index in (1..polynomial.len()).rev() {
            polynomial[index] ^= product(root, polynomial[index - 1]);
        }
        root = product(root, 2);
    }
    polynomial
}

fn interleaved(data: &[u8], version: usize) -> Vec<u8> {
    let count = BLOCKS[version - 1];
    let parity = PARITY[version - 1];
    let short = data.len() / count;
    let short_count = count - data.len() % count;
    let polynomial = generator(parity);
    let mut blocks = Vec::with_capacity(count);
    let mut start = 0;
    for i in 0..count {
        let len = short + usize::from(i >= short_count);
        let part = &data[start..start + len];
        start += len;
        let mut check = vec![0u8; parity];
        for byte in part {
            let coefficient = byte ^ check[0];
            check.rotate_left(1);
            check[parity - 1] = 0;
            for (output, factor) in check.iter_mut().zip(&polynomial[1..]) {
                *output ^= product(coefficient, *factor);
            }
        }
        blocks.push((part, check));
    }
    let mut result = Vec::with_capacity(codewords(version));
    for i in 0..=short {
        for (p, _) in &blocks {
            if let Some(v) = p.get(i) {
                result.push(*v);
            }
        }
    }
    for i in 0..parity {
        for (_, check) in &blocks {
            result.push(check[i]);
        }
    }
    result
}

fn bch(data: usize, degree: usize, polynomial: usize) -> usize {
    let mut remainder = data << degree;
    while remainder >= (1 << degree) {
        let offset = usize::BITS as usize - 1 - remainder.leading_zeros() as usize - degree;
        remainder ^= polynomial << offset;
    }
    (data << degree) | remainder
}

fn format_info(side: usize, mask: usize, mut set: impl FnMut(usize, usize, bool)) {
    let code = bch(mask, 10, 0x537) ^ 0x5412;
    for i in 0..15 {
        let dark = code & (1 << i) != 0;
        let (x, y) = match i {
            0..=5 => (8, i),
            6 => (8, 7),
            7 => (8, 8),
            8 => (7, 8),
            _ => (14 - i, 8),
        };
        set(x, y, dark);
        if i < 8 {
            set(side - 1 - i, 8, dark);
        } else {
            set(8, side - 15 + i, dark);
        }
    }
    set(8, side - 8, true);
}

fn fixed(version: usize) -> Vec<Option<bool>> {
    let n = 17 + 4 * version;
    let mut cells = vec![None; n * n];
    let mut set = |x: usize, y: usize, v: bool| cells[y * n + x] = Some(v);
    for i in 8..n - 8 {
        set(i, 6, i % 2 == 0);
        set(6, i, i % 2 == 0);
    }
    for (a, b) in [(3, 3), (n - 4, 3), (3, n - 4)] {
        for y in b.saturating_sub(4)..=(b + 4).min(n - 1) {
            for x in a.saturating_sub(4)..=(a + 4).min(n - 1) {
                let distance = x.abs_diff(a).max(y.abs_diff(b));
                set(x, y, distance != 2 && distance != 4);
            }
        }
    }
    if version >= 2 {
        let count = version / 7 + 2;
        let step = if version == 32 {
            26
        } else {
            (n - 13).div_ceil(2 * (count - 1)) * 2
        };
        let position = |i: usize| {
            if i == 0 {
                6
            } else {
                n - 7 - step * (count - 1 - i)
            }
        };
        for a in 0..count {
            for b in 0..count {
                if (a == 0 && (b == 0 || b == count - 1)) || (a == count - 1 && b == 0) {
                    continue;
                }
                let (cx, cy) = (position(a), position(b));
                for y in cy - 2..=cy + 2 {
                    for x in cx - 2..=cx + 2 {
                        set(x, y, x.abs_diff(cx).max(y.abs_diff(cy)) != 1);
                    }
                }
            }
        }
    }
    if version >= 7 {
        let bits = bch(version, 12, 0x1f25);
        for i in 0..18 {
            let (x, y) = (n - 11 + i % 3, i / 3);
            let v = bits & (1 << i) != 0;
            set(x, y, v);
            set(y, x, v);
        }
    }
    format_info(n, 0, set);
    cells
}

fn toggle(mask: usize, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (y / 2 + x / 3).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
    }
}

fn matrix(side: usize, layout: &[Option<bool>], data: &[u8], mask: usize) -> Vec<bool> {
    let mut cells: Vec<bool> = layout.iter().map(|v| v.unwrap_or(false)).collect();
    let mut right = side - 1;
    let mut up = true;
    let mut bit = 0;
    while right > 0 {
        if right == 6 {
            right -= 1;
        }
        for r in 0..side {
            let y = if up { side - 1 - r } else { r };
            for x in [right, right - 1] {
                let i = y * side + x;
                if layout[i].is_some() {
                    continue;
                }
                let dark = data
                    .get(bit / 8)
                    .is_some_and(|v| v & (0x80 >> (bit % 8)) != 0);
                cells[i] = dark ^ toggle(mask, x, y);
                bit += 1;
            }
        }
        up = !up;
        right = right.saturating_sub(2);
    }
    format_info(side, mask, |x, y, v| cells[y * side + x] = v);
    cells
}

fn penalty(side: usize, cells: &[bool]) -> usize {
    let mut score = 0;
    for line in 0..side {
        for (start, step) in [(line * side, 1), (line, side)] {
            let mut run = 0;
            let mut recent = 0u16;
            for i in 0..side {
                let bit = u16::from(cells[start + i * step]);
                run = if bit == recent & 1 { run + 1 } else { 1 };
                score += match run {
                    5 => 3,
                    6.. => 1,
                    _ => 0,
                };
                recent = ((recent << 1) | bit) & 0x7ff;
                if i >= 10 && matches!(recent, 0b10111010000 | 0b00001011101) {
                    score += 40;
                }
            }
        }
    }
    for y in 0..side - 1 {
        for x in 0..side - 1 {
            let i = y * side + x;
            if [i + 1, i + side, i + side + 1]
                .iter()
                .all(|&j| cells[i] == cells[j])
            {
                score += 3;
            }
        }
    }
    let dark = cells.iter().filter(|&&v| v).count();
    score + (20 * dark).abs_diff(10 * cells.len()) / cells.len() * 10
}

impl Qr {
    pub fn new(payload: &str) -> Self {
        let Some(version) =
            (1..=40).find(|&v| payload.len() <= capacity(v) - if v <= 9 { 2 } else { 3 })
        else {
            return Self {
                side: 0,
                dark: Vec::new(),
            };
        };
        let side = 17 + 4 * version;
        let layout = fixed(version);
        let bytes = interleaved(&stream(payload.as_bytes(), version), version);
        let dark = (0..8)
            .map(|mask| matrix(side, &layout, &bytes, mask))
            .min_by_key(|cells| penalty(side, cells))
            .unwrap_or_default();
        Self { side, dark }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 固定模拟字节、版本、M 级和掩码，参考矩阵来自项目旧版的 qrcode 编码器。
    fn fingerprint(cells: &[bool]) -> u32 {
        cells.iter().fold(2166136261u32, |h, b| {
            (h ^ u32::from(*b)).wrapping_mul(16777619)
        })
    }

    #[test]
    fn every_qr_version_matches_previous_payment_encoder() {
        let expected = [
            2793598675, 997932255, 1348957454, 3024163622, 1013263231, 3964627512, 3728843719,
            3143655621, 1980389985, 1725062346, 3151111001, 1762383764, 266127845, 3758812726,
            3515697422, 4257608558, 3244582071, 1452341024, 1576610887, 1969070201, 3295000355,
            2192976663, 3573178119, 1396202225, 3525228357, 3629941402, 162445793, 2039547052,
            1742713730, 1477161576, 3513017200, 3189437598, 1456088691, 605770738, 1260869045,
            14321228, 3778561849, 3458641590, 764465902, 1378654709,
        ];
        for version in 1..=40 {
            let layout = fixed(version);
            assert_eq!(
                layout.iter().filter(|c| c.is_none()).count() / 8,
                codewords(version)
            );
            let bytes = interleaved(&stream(b"mock-42", version), version);
            let matrix = matrix(17 + version * 4, &layout, &bytes, (version - 1) % 8);
            assert_eq!(
                fingerprint(&matrix),
                expected[version - 1],
                "版本 {version} 的付款二维码不匹配"
            );
        }
    }

    #[test]
    fn payment_url_non_ascii_and_boundary_sizes() {
        for (payload, version, hashes) in [
            (
                "https://pay.example.invalid/order/test-42?value=20.50".to_owned(),
                4,
                [
                    3644568025, 317933787, 1919313754, 312457518, 367105327, 544427385, 1162410730,
                    4037042396,
                ],
            ),
            (
                "模拟订单-20261226".to_owned(),
                2,
                [
                    2567476491, 2496976597, 697325857, 4143148503, 86174985, 3095116428,
                    1632550275, 2842487773,
                ],
            ),
            (
                "a".repeat(2331),
                40,
                [
                    1786819481, 3771361490, 2090577607, 1047564565, 1847316359, 3678971197,
                    3308684201, 3330607915,
                ],
            ),
        ] {
            let qr = Qr::new(&payload);
            assert_eq!(qr.side, 17 + 4 * version);
            assert!(hashes.contains(&fingerprint(&qr.dark)));
        }
        assert!(Qr::new(&"a".repeat(2332)).dark.is_empty());
    }
}
