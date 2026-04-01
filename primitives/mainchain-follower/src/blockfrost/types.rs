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

use serde::Deserialize;

/// A transaction entry returned from `/addresses/{addr}/transactions`.
#[derive(Debug, Deserialize)]
pub struct AddrTx {
	pub tx_hash: String,
	/// Position of the transaction within its block (tx_index_in_block).
	pub tx_index: i32,
	pub block_height: i32,
	pub block_time: i32,
}

/// A transaction entry returned from `/assets/{subject}/transactions`.
#[derive(Debug, Deserialize)]
pub struct AssetTx {
	pub tx_hash: String,
	pub tx_index: i32,
	pub block_height: i32,
	pub block_time: i32,
}

/// Inputs and outputs of a transaction from `/txs/{hash}/utxos`.
#[derive(Debug, Deserialize)]
pub struct TxUtxos {
	pub inputs: Vec<TxInput>,
	pub outputs: Vec<TxOutput>,
}

/// A transaction input (a UTxO being spent).
/// `tx_hash` and `output_index` identify the UTxO being spent (its creating tx).
#[derive(Debug, Deserialize)]
pub struct TxInput {
	/// Hash of the transaction that created this UTxO (not the spending tx).
	pub tx_hash: String,
	pub output_index: u32,
	/// Bech32 address of the UTxO being spent, if resolvable.
	pub address: Option<String>,
	pub amount: Vec<Amount>,
	pub data_hash: Option<String>,
	/// Hex-encoded inline datum CBOR, if present.
	pub inline_datum: Option<String>,
}

/// A transaction output.
#[derive(Debug, Deserialize)]
pub struct TxOutput {
	pub address: String,
	pub output_index: u32,
	pub amount: Vec<Amount>,
	pub data_hash: Option<String>,
	/// Hex-encoded inline datum CBOR, if present.
	pub inline_datum: Option<String>,
}

/// An asset amount entry. `unit` is either `"lovelace"` or `{policy_hex}{name_hex}`.
#[derive(Debug, Deserialize)]
pub struct Amount {
	pub unit: String,
	pub quantity: String,
}

impl Amount {
	pub fn quantity_u128(&self) -> Option<u128> {
		self.quantity.parse().ok()
	}
}

/// Block info from `/blocks/{hash_or_number}`.
#[derive(Debug, Deserialize)]
pub struct Block {
	pub hash: String,
	pub height: i32,
	pub epoch: Option<i32>,
	/// Unix timestamp (seconds).
	pub time: i32,
	pub tx_count: i32,
}

/// Datum CBOR from `/scripts/datum/{hash}/cbor`.
#[derive(Debug, Deserialize)]
pub struct DatumCbor {
	/// Hex-encoded CBOR bytes.
	pub cbor: String,
}

/// A UTxO entry from `/addresses/{addr}/utxos` or `/addresses/{addr}/utxos/{asset}`.
#[derive(Debug, Deserialize)]
pub struct AddressUtxo {
	pub tx_hash: String,
	pub output_index: u32,
	pub amount: Vec<Amount>,
	/// Block hash of the block that contains this UTxO's creation transaction.
	pub block: String,
	pub block_height: Option<i32>,
	pub block_time: Option<i32>,
	pub data_hash: Option<String>,
	pub inline_datum: Option<String>,
}

/// An entry for the stake distribution of an epoch from `/epochs/{epoch}/stakes`.
/// Note: This is a custom endpoint for Dolos MiniBF.
#[derive(Debug, Deserialize, Clone)]
pub struct EpochStake {
	pub pool_id: String,
	pub active_stake: String,
}

/// Parameters for an epoch from `/epochs/{epoch}/parameters`.
#[derive(Debug, Deserialize, Clone)]
pub struct EpochParams {
	pub epoch: i32,
	pub nonce: String,
}

/// An entry from `/assets/{asset_subject}/addresses`.
#[derive(Debug, Deserialize)]
pub struct AssetAddress {
	pub address: String,
	pub quantity: String,
}
