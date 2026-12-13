// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Naming scripts of the automation's import, in Picard's syntax: the default and the presets
//! the preferences offer. Shared by the engine and both user interfaces.

/// The default naming script: `Artist/Album (Year)/01 Title`, with the disc in front of the
/// track number on releases with more than one disc.
pub const DEFAULT_NAMING: &str = "$if2(%albumartist%,%artist%)/%album%$if(%date%, \\($left(%date%,4)\\))/$if($gt(%totaldiscs%,1),%discnumber%-,)$num(%tracknumber%,2) %title%";

/// A ready-made naming script the Automation preferences offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamingPreset {
    /// What the picker shows.
    pub name: &'static str,
    /// The script, in tagcore's Picard syntax, on one line.
    pub script: &'static str,
}

/// The built-in naming scripts: Picard's three presets (as Picard saves them, with their line
/// breaks left out, which Picard ignores) and common layouts of other tools. `%_multiartist%`
/// is set on releases whose tracks have different artists.
pub const NAMING_PRESETS: &[NamingPreset] = &[
    NamingPreset {
        name: "Picard Preset 1",
        script: "$if2(%albumartist%,%artist%)/$if(%albumartist%,%album%/,)$if($gt(%totaldiscs%,1),$if($gt(%totaldiscs%,9),$num(%discnumber%,2),%discnumber%)-,)$if($and(%albumartist%,%tracknumber%),$num(%tracknumber%,2) ,)$if(%_multiartist%,%artist% - ,)%title%",
    },
    NamingPreset {
        name: "Picard Preset 2",
        script: "%albumartist%/%album%/%tracknumber%. %title%",
    },
    NamingPreset {
        name: "Picard Preset 3",
        script: "$if2(%albumartist%,%artist%)/$if(%albumartist%,%album%/,)$if($gt(%totaldiscs%,1),%discnumber%-,)$if($and(%albumartist%,%tracknumber%),$num(%tracknumber%,2) ,)$if(%_multiartist%,%artist% - ,)%title%",
    },
    NamingPreset {
        name: "Artist/Album (Year)/[Disc-]NN Title (orf default)",
        script: DEFAULT_NAMING,
    },
    NamingPreset {
        name: "Artist/Year - Album/[Disc-]NN - Title",
        script: "$if2(%albumartist%,%artist%)/$if(%date%,$left(%date%,4) - ,)%album%/$if($gt(%totaldiscs%,1),%discnumber%-,)$num(%tracknumber%,2) - %title%",
    },
    NamingPreset {
        name: "beets default (Compilations/)",
        script: "$if(%_multiartist%,Compilations,$if2(%albumartist%,%artist%))/%album%/$if($gt(%totaldiscs%,1),%discnumber%-,)$num(%tracknumber%,2) %title%",
    },
    NamingPreset {
        name: "Plex / Navidrome / Lidarr (Disc N folders)",
        script: "$if2(%albumartist%,%artist%)/%album%$if(%date%, \\($left(%date%,4)\\))/$if($gt(%totaldiscs%,1),Disc %discnumber%/,)$num(%tracknumber%,2) - $if(%_multiartist%,%artist% - ,)%title%",
    },
];
