//! Deterministic procedural 2.5D merino-knit bot avatar specification.
//!
//! Each bot name maps deterministically (with zero external dependencies) to a
//! [`BotAvatarSpec`] describing its knitted silhouette (`shape`), merino yarn
//! color (`yarn_color`), and luminous pill-eye color (`eye_color`).

use serde::{Deserialize, Serialize};

use crate::DriverError;

/// Knitted 2.5D silhouette variants for procedural bot avatars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAvatarShape {
    Squircle,
    Beanie,
    Pebble,
    Dome,
    Capsule,
}

impl BotAvatarShape {
    /// All supported silhouette variants in deterministic indexing order.
    pub const ALL: [Self; 5] = [
        Self::Squircle,
        Self::Beanie,
        Self::Pebble,
        Self::Dome,
        Self::Capsule,
    ];

    /// Stable lowercase identifier matching JSON serialization.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Squircle => "squircle",
            Self::Beanie => "beanie",
            Self::Pebble => "pebble",
            Self::Dome => "dome",
            Self::Capsule => "capsule",
        }
    }
}

/// Curated ribbed merino wool yarn palette (hex `#RRGGBB`).
pub const BOT_AVATAR_YARN_PALETTE: [&str; 10] = [
    "#4a647c", // Slate Blue (signature Tacet merino)
    "#9d5034", // Terracotta Rust
    "#cfc7b4", // Oatmeal Cream
    "#5c7459", // Sage Green
    "#3c4754", // Charcoal Knit
    "#b58536", // Ochre Mustard
    "#6c2d3a", // Mulberry Burgundy
    "#b4a188", // Warm Sand
    "#364962", // Deep Navy
    "#3f5a44", // Forest Pine
];

/// Curated luminous pill-eye glow palette (hex `#RRGGBB`).
pub const BOT_AVATAR_EYE_PALETTE: [&str; 8] = [
    "#5ce8ff", // Cyan Glow (signature Tacet eyes)
    "#ffbe66", // Warm Amber
    "#c68cff", // Soft Lavender
    "#54f0a8", // Mint Emerald
    "#ff8473", // Coral Peach
    "#4ef2d8", // Electric Teal
    "#ffd166", // Golden Honey
    "#7dd3fc", // Ice Blue
];

/// Deterministic visual specification for a 2.5D knitted merino bot avatar.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BotAvatarSpec {
    pub shape: BotAvatarShape,
    pub yarn_color: String,
    pub eye_color: String,
}

impl BotAvatarSpec {
    /// Generates a deterministic [`BotAvatarSpec`] from the bot's name.
    ///
    /// Normalization trims surrounding whitespace and lowercases Unicode
    /// characters so `"Tacet"`, `" tacet "`, and `"Étude"` / `"étude"` always
    /// match the frontend TypeScript implementation.
    /// The `"tacet"` flagship identity resolves to the signature slate-blue
    /// squircle with cyan pill eyes.
    pub fn from_name(name: &str) -> Self {
        let normalized = name.trim().to_lowercase();
        if normalized == "tacet" {
            return Self {
                shape: BotAvatarShape::Squircle,
                yarn_color: BOT_AVATAR_YARN_PALETTE[0].to_string(),
                eye_color: BOT_AVATAR_EYE_PALETTE[0].to_string(),
            };
        }

        let shape_hash = fnv1a_32_domain(b"shape:", normalized.as_bytes());
        let yarn_hash = fnv1a_32_domain(b"yarn:", normalized.as_bytes());
        let eye_hash = fnv1a_32_domain(b"eye:", normalized.as_bytes());

        let shape = BotAvatarShape::ALL[(shape_hash as usize) % BotAvatarShape::ALL.len()];
        let yarn_color =
            BOT_AVATAR_YARN_PALETTE[(yarn_hash as usize) % BOT_AVATAR_YARN_PALETTE.len()];
        let eye_color = BOT_AVATAR_EYE_PALETTE[(eye_hash as usize) % BOT_AVATAR_EYE_PALETTE.len()];

        Self {
            shape,
            yarn_color: yarn_color.to_string(),
            eye_color: eye_color.to_string(),
        }
    }

    /// Validates that both `yarn_color` and `eye_color` are strict `#RRGGBB`
    /// hexadecimal color literals.
    pub fn validate(&self) -> Result<(), DriverError> {
        if !is_valid_hex_color(&self.yarn_color) {
            return Err(DriverError::Io(
                "avatar yarn_color must be a #RRGGBB hex color".to_string(),
            ));
        }
        if !is_valid_hex_color(&self.eye_color) {
            return Err(DriverError::Io(
                "avatar eye_color must be a #RRGGBB hex color".to_string(),
            ));
        }
        Ok(())
    }
}

/// Validates a `#RRGGBB` ASCII hex color literal.
pub fn is_valid_hex_color(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// 32-bit FNV-1a hash with an explicit domain separator prefix.
///
/// Mirrors the frontend TypeScript implementation bit-for-bit using standard
/// 32-bit unsigned wrapping multiplication (`0x0100_0193`).
fn fnv1a_32_domain(domain: &[u8], data: &[u8]) -> u32 {
    const OFFSET_BASIS: u32 = 0x811c_9dc5;
    const PRIME: u32 = 0x0100_0193;

    let mut hash = OFFSET_BASIS;
    for &byte in domain.iter().chain(data.iter()) {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_name_is_deterministic_and_case_insensitive() {
        let a = BotAvatarSpec::from_name("Research");
        let b = BotAvatarSpec::from_name("  research  ");
        assert_eq!(a, b);
        assert!(a.validate().is_ok());
        assert_eq!(
            BotAvatarSpec::from_name("Étude"),
            BotAvatarSpec::from_name("étude")
        );
    }

    #[test]
    fn flagship_tacet_name_resolves_to_signature_squircle() {
        let spec = BotAvatarSpec::from_name("Tacet");
        assert_eq!(spec.shape, BotAvatarShape::Squircle);
        assert_eq!(spec.yarn_color, "#4a647c");
        assert_eq!(spec.eye_color, "#5ce8ff");
    }

    #[test]
    fn covers_all_five_shapes_across_names() {
        let mut seen = std::collections::HashSet::new();
        for index in 0..64 {
            let spec = BotAvatarSpec::from_name(&format!("bot-{index}"));
            assert!(spec.validate().is_ok());
            seen.insert(spec.shape);
        }
        assert_eq!(seen.len(), BotAvatarShape::ALL.len());
    }

    #[test]
    fn validates_hex_color_bounds() {
        let valid = BotAvatarSpec {
            shape: BotAvatarShape::Beanie,
            yarn_color: "#9d5034".to_string(),
            eye_color: "#ffbe66".to_string(),
        };
        assert!(valid.validate().is_ok());

        let bad_yarn = BotAvatarSpec {
            shape: BotAvatarShape::Dome,
            yarn_color: "red".to_string(),
            eye_color: "#ffbe66".to_string(),
        };
        assert!(bad_yarn.validate().is_err());

        let bad_eye = BotAvatarSpec {
            shape: BotAvatarShape::Capsule,
            yarn_color: "#4a647c".to_string(),
            eye_color: "#12345".to_string(),
        };
        assert!(bad_eye.validate().is_err());
    }

    #[test]
    fn json_round_trip_uses_snake_case_shapes() {
        for shape in BotAvatarShape::ALL {
            let spec = BotAvatarSpec {
                shape,
                yarn_color: "#4a647c".to_string(),
                eye_color: "#5ce8ff".to_string(),
            };
            let encoded = serde_json::to_string(&spec).expect("serialize avatar spec");
            assert!(encoded.contains(shape.as_str()));
            let decoded: BotAvatarSpec =
                serde_json::from_str(&encoded).expect("deserialize avatar spec");
            assert_eq!(decoded, spec);
        }
    }

    #[test]
    fn cross_language_parity_vectors() {
        // Locked reference vectors shared bit-for-bit with `ui/tests/botAvatar.test.ts`.
        let vectors = [
            ("tacet", BotAvatarShape::Squircle, "#4a647c", "#5ce8ff"),
            ("research", BotAvatarShape::Squircle, "#4a647c", "#4ef2d8"),
            ("inbox", BotAvatarShape::Beanie, "#b58536", "#5ce8ff"),
            ("monitor", BotAvatarShape::Capsule, "#5c7459", "#ffd166"),
            ("synthesis", BotAvatarShape::Pebble, "#b4a188", "#c68cff"),
            ("dev", BotAvatarShape::Beanie, "#cfc7b4", "#7dd3fc"),
            ("reviewer", BotAvatarShape::Beanie, "#6c2d3a", "#54f0a8"),
        ];
        for (name, shape, yarn, eye) in vectors {
            let actual = BotAvatarSpec::from_name(name);
            assert_eq!(actual.shape, shape, "shape mismatch for {name}");
            assert_eq!(actual.yarn_color, yarn, "yarn_color mismatch for {name}");
            assert_eq!(actual.eye_color, eye, "eye_color mismatch for {name}");
        }
    }
}
