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
// it is, is not in the table.

import Foundation

let ranges: [ClosedRange<UInt32>] = [
    0x3400...0x4DBF,   // ideographs, extension A
    0x4E00...0x9FFF,   // ideographs
    0xF900...0xFAFF,   // compatibility ideographs
    0x20000...0x2FA1F, // ideographs, the supplementary planes
]

var pairs: [(UInt32, UInt32)] = []
let transform = StringTransform("Hant-Hans")
for range in ranges {
    for code in range {
        guard let scalar = Unicode.Scalar(code) else { continue }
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
