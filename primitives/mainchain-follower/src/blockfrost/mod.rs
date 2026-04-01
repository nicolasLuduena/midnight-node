// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Blockfrost-compatible data sources for the Midnight mainchain follower.
//!
//! This module implements [`MidnightCNightObservationDataSource`] and
//! [`FederatedAuthorityObservationDataSource`] by querying a Blockfrost-compatible REST API.
//! The intended backend is **dolos MiniBF**, but the implementation is also compatible with the
//! public [Blockfrost.io](https://blockfrost.io) API.
//!
//! ## Configuration
//!
//! Create a [`client::BlockfrostClient`] with the base URL of your MiniBF/Blockfrost endpoint
//! and an optional project_id API key, then pass it to the data source constructors:
//!
//! ```rust,no_run
//! use midnight_primitives_mainchain_follower::blockfrost::{
//!     client::BlockfrostClient,
//!     cnight::BlockfrostCNightDataSource,
//!     authority::BlockfrostAuthorityDataSource,
//! };
//!
//! let client = BlockfrostClient::new(
//!     "http://localhost:3000".to_string(), // dolos MiniBF address
//!     None,                                // no project_id needed for dolos
//! );
//! let cnight_ds = BlockfrostCNightDataSource::new(client.clone());
//! let authority_ds = BlockfrostAuthorityDataSource::new(client);
//! ```

pub mod authority;
pub mod candidates;
pub mod client;
pub mod cnight;
mod types;
