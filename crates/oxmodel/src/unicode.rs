//! Which characters names can have, for the oldest Python the generated code is for.

/// First and last of the letters that Python 3.12 (Unicode 15.0) doesn't know as such, but
/// `unicode-ident` 1.0.27 does. In Python, they are the `c` with `not ("a" + c).isidentifier()`.
const NEWER: &[(char, char)] = &[
    ('\u{558}', '\u{558}'),
    ('\u{58b}', '\u{58c}'),
    ('\u{5c8}', '\u{5c9}'),
    ('\u{88f}', '\u{88f}'),
    ('\u{897}', '\u{897}'),
    ('\u{b53}', '\u{b54}'),
    ('\u{c5c}', '\u{c5c}'),
    ('\u{cdc}', '\u{cdc}'),
    ('\u{1acf}', '\u{1af0}'),
    ('\u{1c89}', '\u{1c8a}'),
    ('\u{200c}', '\u{200d}'),
    ('\u{208f}', '\u{208f}'),
    ('\u{209d}', '\u{209f}'),
    ('\u{30fb}', '\u{30fb}'),
    ('\u{a7cb}', '\u{a7cf}'),
    ('\u{a7d2}', '\u{a7d2}'),
    ('\u{a7d4}', '\u{a7d4}'),
    ('\u{a7da}', '\u{a7dd}'),
    ('\u{a7e2}', '\u{a7e2}'),
    ('\u{a7f1}', '\u{a7f1}'),
    ('\u{ab6c}', '\u{ab6d}'),
    ('\u{ff65}', '\u{ff65}'),
    ('\u{105c0}', '\u{105f3}'),
    ('\u{107bb}', '\u{107bf}'),
    ('\u{10940}', '\u{10959}'),
    ('\u{10d40}', '\u{10d65}'),
    ('\u{10d69}', '\u{10d6d}'),
    ('\u{10d6f}', '\u{10d85}'),
    ('\u{10ec2}', '\u{10ec7}'),
    ('\u{10ecb}', '\u{10ecf}'),
    ('\u{10ed9}', '\u{10eee}'),
    ('\u{10ef0}', '\u{10efc}'),
    ('\u{11380}', '\u{11389}'),
    ('\u{1138b}', '\u{1138b}'),
    ('\u{1138e}', '\u{1138e}'),
    ('\u{11390}', '\u{113b5}'),
    ('\u{113b7}', '\u{113c0}'),
    ('\u{113c2}', '\u{113c2}'),
    ('\u{113c5}', '\u{113c5}'),
    ('\u{113c7}', '\u{113ca}'),
    ('\u{113cc}', '\u{113d3}'),
    ('\u{113e1}', '\u{113e2}'),
    ('\u{116d0}', '\u{116e3}'),
    ('\u{11b0a}', '\u{11b0a}'),
    ('\u{11b60}', '\u{11b67}'),
    ('\u{11bc0}', '\u{11be0}'),
    ('\u{11bf0}', '\u{11bf9}'),
    ('\u{11db0}', '\u{11ddb}'),
    ('\u{11de0}', '\u{11de9}'),
    ('\u{11df0}', '\u{11df1}'),
    ('\u{11f5a}', '\u{11f5a}'),
    ('\u{1246f}', '\u{1246f}'),
    ('\u{12475}', '\u{1247f}'),
    ('\u{12550}', '\u{12686}'),
    ('\u{13460}', '\u{143fa}'),
    ('\u{16100}', '\u{16139}'),
    ('\u{16d40}', '\u{16d6c}'),
    ('\u{16d70}', '\u{16d79}'),
    ('\u{16ea0}', '\u{16eb8}'),
    ('\u{16ebb}', '\u{16ed3}'),
    ('\u{16ff2}', '\u{16ff6}'),
    ('\u{187f8}', '\u{187ff}'),
    ('\u{18cd6}', '\u{18cda}'),
    ('\u{18cff}', '\u{18cff}'),
    ('\u{18d09}', '\u{18d20}'),
    ('\u{18d80}', '\u{18df2}'),
    ('\u{18e00}', '\u{19191}'),
    ('\u{191a0}', '\u{191d2}'),
    ('\u{1b123}', '\u{1b128}'),
    ('\u{1b168}', '\u{1b168}'),
    ('\u{1ccf0}', '\u{1ccf9}'),
    ('\u{1d127}', '\u{1d128}'),
    ('\u{1d250}', '\u{1d252}'),
    ('\u{1d25b}', '\u{1d25c}'),
    ('\u{1d25f}', '\u{1d25f}'),
    ('\u{1d280}', '\u{1d281}'),
    ('\u{1d6a6}', '\u{1d6a6}'),
    ('\u{1df1f}', '\u{1df24}'),
    ('\u{1df2b}', '\u{1df81}'),
    ('\u{1df90}', '\u{1df96}'),
    ('\u{1dfcd}', '\u{1dfff}'),
    ('\u{1e5d0}', '\u{1e5fa}'),
    ('\u{1e6c0}', '\u{1e6de}'),
    ('\u{1e6e0}', '\u{1e6f5}'),
    ('\u{1e6fe}', '\u{1e6ff}'),
    ('\u{2b73a}', '\u{2b73f}'),
    ('\u{2b81e}', '\u{2b81e}'),
    ('\u{2cea2}', '\u{2cead}'),
    ('\u{2ebf0}', '\u{2ee5d}'),
    ('\u{323b0}', '\u{33479}'),
    ('\u{3d000}', '\u{3fc3f}'),
];

fn is_newer(c: char) -> bool {
    let next = NEWER.partition_point(|(first, _)| *first <= c);
    next > 0 && c <= NEWER[next - 1].1
}

/// Whether a name can start with this character. Not with `_`, which has a meaning of its own.
pub fn is_start(c: char) -> bool {
    unicode_ident::is_xid_start(c) && !is_newer(c)
}

pub fn is_continue(c: char) -> bool {
    unicode_ident::is_xid_continue(c) && !is_newer(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_python_knows() {
        for c in ['a', 'é', 'ж', '日', '\u{31350}'] {
            assert!(is_start(c) && is_continue(c), "{c}");
        }
        assert!(is_continue('1') && !is_start('1'));
        // An Armenian letter of Unicode 18, the Japanese middle dot, the first and the last range
        for c in ['\u{558}', '\u{30fb}', '\u{3d000}', '\u{3fc3f}', '-'] {
            assert!(!is_start(c) && !is_continue(c), "{c}");
        }
        assert!(NEWER.is_sorted());
    }
}
