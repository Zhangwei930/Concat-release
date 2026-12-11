// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

// Writes src/crates/concat-speech/src/hans_table.rs: each traditional
// Chinese character the Unicode CLDR/ICU "Hant-Hans" transform writes as
// one other character, with that simplified character. Run on a Mac, from
// the repository's root:
//
//     swift scripts/hans-table.swift
//
// The transform's data is Unicode's (the Unicode License v3; see
// THIRD_PARTY_NOTICES.md). A character it writes as several, or leaves as
// it is, is not in the table; nor is one simplified Chinese writes too
// (`kept`), which the transform would change in text already simplified.

import Foundation

let ranges: [ClosedRange<UInt32>] = [
    0x3400...0x4DBF,   // ideographs, extension A
    0x4E00...0x9FFF,   // ideographs
    0xF900...0xFAFF,   // compatibility ideographs
    0x20000...0x2FA1F, // ideographs, the supplementary planes
]

// Characters simplified Chinese writes as they are, which the transform
// would change anyway: in some words only (乾隆, 著作, 狼藉, 夥颐 - the
// words where they are traditional are concat-speech's phrases), in all
// of them (俱乐部, 姊妹, 摔跤, 大阪, 哪吒), or backwards (苎 is the
// simplified form of 苧).
let kept: Set<UInt32> = [
    0x4E7E, // 乾
    0x8457, // 著
    0x85C9, // 藉
    0x5925, // 夥
    0x4FF1, // 俱
    0x59CA, // 姊
    0x8DE4, // 跤
    0x962A, // 阪
    0x5412, // 吒
    0x82CE, // 苎
]

var pairs: [(UInt32, UInt32)] = []
let transform = StringTransform("Hant-Hans")
for range in ranges {
    for code in range {
        guard !kept.contains(code), let scalar = Unicode.Scalar(code) else { continue }
        let one = String(Character(scalar))
        guard let out = one.applyingTransform(transform, reverse: false) else { continue }
        let scalars = Array(out.unicodeScalars)
        if scalars.count == 1, scalars[0].value != code {
            pairs.append((code, scalars[0].value))
        }
    }
}

var text = """
// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Traditional Chinese characters and the simplified one each is written
//! as, by code point, in order: Unicode's "Hant-Hans" transform, one
//! character for one. Written by `scripts/hans-table.swift`; not edited
//! by hand.

/// (traditional, simplified), by the traditional's code point.
pub(crate) static HANS: [(u32, u32); \(pairs.count)] = [

"""
for (from, to) in pairs {
    text += String(format: "    (0x%X, 0x%X),\n", from, to)
}
text += "];\n"

let out = URL(fileURLWithPath: "src/crates/concat-speech/src/hans_table.rs")
try text.write(to: out, atomically: true, encoding: .utf8)
print("\(pairs.count) characters written to \(out.path)")
