// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's events, webhooks and scripts, shared by `orfd` and the desktop's local engine: the
//! event bus and the payloads events carry, the webhooks and scripts that listen to it, the
//! record of each webhook's last delivery, and the conversions between the API's
//! [`Integrations`](orf_api::v1::Integrations) and slskd's `integration` settings tree.

pub mod deliver;
pub mod events;
pub mod ids;
pub mod integrations;
pub mod payload;
pub mod settings;
pub mod time;
pub mod tree;
