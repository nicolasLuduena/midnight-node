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

use super::types::*;
use std::time::Duration;

const PAGE_SIZE: u32 = 100;

/// Typed errors from Blockfrost HTTP calls.
#[derive(Debug, thiserror::Error)]
pub enum BlockfrostError {
	#[error("HTTP transport error: {0}")]
	Http(#[from] reqwest::Error),
	#[error("Blockfrost HTTP {status} from {url}: {body}")]
	ApiError { status: u16, url: String, body: String },
}

/// A thin async HTTP client for the Blockfrost (or MiniBF-compatible) REST API.
///
/// The client is cheaply cloneable – the underlying `reqwest::Client` uses an internal `Arc`.
#[derive(Clone, Debug)]
pub struct BlockfrostClient {
	base_url: String,
	/// Optional API key sent as the `project_id` header (required by Blockfrost.io, not needed for dolos MiniBF).
	project_id: Option<String>,
	http: reqwest::Client,
}

impl BlockfrostClient {
	pub fn new(base_url: String, project_id: Option<String>) -> Self {
		Self {
			base_url: base_url.trim_end_matches('/').to_string(),
			project_id,
			http: reqwest::Client::builder()
				.timeout(Duration::from_secs(30))
				.build()
				.expect("failed to build reqwest client"),
		}
	}

	fn req(&self, url: &str) -> reqwest::RequestBuilder {
		let req = self.http.get(url);
		if let Some(ref pid) = self.project_id {
			req.header("project_id", pid)
		} else {
			req
		}
	}

	async fn get_json<T: serde::de::DeserializeOwned>(
		&self,
		url: &str,
	) -> Result<T, BlockfrostError> {
		let resp = self.req(url).send().await?;
		if !resp.status().is_success() {
			let status = resp.status().as_u16();
			let body = resp.text().await.unwrap_or_default();
			return Err(BlockfrostError::ApiError { status, url: url.to_string(), body });
		}
		let body = resp.text().await?;
		serde_json::from_str(&body).map_err(|e| BlockfrostError::ApiError {
			status: 200,
			url: url.to_string(),
			body: format!("decode error: {e} — response: {body}"),
		})
	}

	/// Like `get_json`, but returns `None` on 404 instead of an error.
	async fn get_json_maybe<T: serde::de::DeserializeOwned>(
		&self,
		url: &str,
	) -> Result<Option<T>, BlockfrostError> {
		let resp = self.req(url).send().await?;
		if resp.status().as_u16() == 404 {
			return Ok(None);
		}
		if !resp.status().is_success() {
			let status = resp.status().as_u16();
			let body = resp.text().await.unwrap_or_default();
			return Err(BlockfrostError::ApiError { status, url: url.to_string(), body });
		}
		let body = resp.text().await?;
		Ok(Some(serde_json::from_str(&body).map_err(|e| BlockfrostError::ApiError {
			status: 200,
			url: url.to_string(),
			body: format!("decode error: {e} — response: {body}"),
		})?))
	}

	// ── Block ──────────────────────────────────────────────────────────────────

	/// `GET /blocks/{hash_or_number}`
	pub async fn block(&self, hash_or_number: &str) -> Result<Block, BlockfrostError> {
		self.get_json(&format!("{}/blocks/{}", self.base_url, hash_or_number)).await
	}

	/// `GET /blocks/latest`
	pub async fn block_latest(&self) -> Result<Block, BlockfrostError> {
		self.get_json(&format!("{}/blocks/latest", self.base_url)).await
	}

	// ── Epochs ─────────────────────────────────────────────────────────────────

	/// `GET /epochs/{epoch}/stakes`
	pub async fn epoch_stakes(&self, epoch: u32) -> Result<Vec<EpochStake>, BlockfrostError> {
		self.get_json(&format!("{}/epochs/{}/stakes", self.base_url, epoch)).await
	}

	/// `GET /epochs/{epoch}/parameters`
	pub async fn epoch_parameters(&self, epoch: u32) -> Result<EpochParams, BlockfrostError> {
		self.get_json(&format!("{}/epochs/{}/parameters", self.base_url, epoch)).await
	}

	// ── Transactions ───────────────────────────────────────────────────────────

	/// `GET /txs/{tx_hash}/utxos`
	pub async fn tx_utxos(&self, tx_hash: &str) -> Result<TxUtxos, BlockfrostError> {
		self.get_json(&format!("{}/txs/{}/utxos", self.base_url, tx_hash)).await
	}

	// ── Datums ────────────────────────────────────────────────────────────────

	/// `GET /scripts/datum/{datum_hash}/cbor`  Returns `None` when the datum is not found.
	pub async fn datum_cbor(
		&self,
		datum_hash: &str,
	) -> Result<Option<DatumCbor>, BlockfrostError> {
		self.get_json_maybe(&format!(
			"{}/scripts/datum/{}/cbor",
			self.base_url, datum_hash
		))
		.await
	}

	// ── Address UTxOs ─────────────────────────────────────────────────────────

	/// `GET /addresses/{address}/utxos`  Returns all current unspent UTxOs at the address.
	pub async fn address_utxos(
		&self,
		address: &str,
		order: &str,
		count: u32,
	) -> Result<Vec<AddressUtxo>, BlockfrostError> {
		let url =
			format!("{}/addresses/{}/utxos?order={}&count={}", self.base_url, address, order, count);
		match self.get_json_maybe::<Vec<AddressUtxo>>(&url).await? {
			Some(v) => Ok(v),
			None => Ok(vec![]),
		}
	}

	// ── Assets ────────────────────────────────────────────────────────────────

	/// `GET /assets/{asset_subject}/addresses`
	pub async fn asset_addresses(
		&self,
		asset_subject: &str,
		count: u32,
		page: u32,
	) -> Result<Vec<AssetAddress>, BlockfrostError> {
		self.get_json(&format!(
			"{}/assets/{}/addresses?count={}&page={}",
			self.base_url, asset_subject, count, page
		))
		.await
	}

	/// `GET /assets/{asset_subject}/addresses`  Returns all pages.
	pub async fn all_asset_addresses(
		&self,
		asset_subject: &str,
	) -> Result<Vec<AssetAddress>, BlockfrostError> {
		let mut all: Vec<AssetAddress> = Vec::new();
		let mut page = 1u32;
		loop {
			let url = format!(
				"{}/assets/{}/addresses?count={}&page={}",
				self.base_url, asset_subject, PAGE_SIZE, page
			);
			let resp = self.req(&url).send().await?;
			if resp.status().as_u16() == 404 {
				break;
			}
			if !resp.status().is_success() {
				let status = resp.status().as_u16();
				let body = resp.text().await.unwrap_or_default();
				return Err(BlockfrostError::ApiError { status, url, body });
			}
			let body = resp.text().await?;
			let page_results: Vec<AssetAddress> =
				serde_json::from_str(&body).map_err(|e| BlockfrostError::ApiError {
					status: 200,
					url,
					body: format!("decode error: {e} — response: {body}"),
				})?;
			let done = page_results.len() < PAGE_SIZE as usize;
			all.extend(page_results);
			if done {
				break;
			}
			page += 1;
		}
		Ok(all)
	}

	/// `GET /addresses/{address}/transactions?from=…&to=…`  Returns all pages.
	///
	/// `from` format: `block_number[:tx_index]`  `to` format: `block_number`
	pub async fn all_address_transactions(
		&self,
		address: &str,
		from: &str,
		to: &str,
	) -> Result<Vec<AddrTx>, BlockfrostError> {
		let mut all: Vec<AddrTx> = Vec::new();
		let mut page = 1u32;
		loop {
			let url = format!(
				"{}/addresses/{}/transactions?from={}&to={}&order=asc&count={}&page={}",
				self.base_url, address, from, to, PAGE_SIZE, page
			);
			let resp = self.req(&url).send().await?;
			if resp.status().as_u16() == 404 {
				break;
			}
			if !resp.status().is_success() {
				let status = resp.status().as_u16();
				let body = resp.text().await.unwrap_or_default();
				return Err(BlockfrostError::ApiError { status, url, body });
			}
			let body = resp.text().await?;
			let page_results: Vec<AddrTx> =
				serde_json::from_str(&body).map_err(|e| BlockfrostError::ApiError {
					status: 200,
					url,
					body: format!("decode error: {e} — response: {body}"),
				})?;
			let done = page_results.len() < PAGE_SIZE as usize;
			all.extend(page_results);
			if done {
				break;
			}
			page += 1;
		}
		Ok(all)
	}

	/// `GET /addresses/{address}/transactions?to=…`  Returns all pages up to a block.
	pub async fn all_address_transactions_to(
		&self,
		address: &str,
		to: u32,
	) -> Result<Vec<AddrTx>, BlockfrostError> {
		let mut all: Vec<AddrTx> = Vec::new();
		let mut page = 1u32;
		loop {
			let url = format!(
				"{}/addresses/{}/transactions?to={}&order=asc&count={}&page={}",
				self.base_url, address, to, PAGE_SIZE, page
			);
			let resp = self.req(&url).send().await?;
			if resp.status().as_u16() == 404 {
				break;
			}
			if !resp.status().is_success() {
				let status = resp.status().as_u16();
				let body = resp.text().await.unwrap_or_default();
				return Err(BlockfrostError::ApiError { status, url, body });
			}
			let body = resp.text().await?;
			let page_results: Vec<AddrTx> =
				serde_json::from_str(&body).map_err(|e| BlockfrostError::ApiError {
					status: 200,
					url,
					body: format!("decode error: {e} — response: {body}"),
				})?;
			let done = page_results.len() < PAGE_SIZE as usize;
			all.extend(page_results);
			if done {
				break;
			}
			page += 1;
		}
		Ok(all)
	}

	/// `GET /assets/{asset_subject}/transactions?from=…&to=…`  Returns all pages.
	pub async fn all_asset_transactions(
		&self,
		asset_subject: &str,
		from: &str,
		to: &str,
	) -> Result<Vec<AssetTx>, BlockfrostError> {
		let mut all: Vec<AssetTx> = Vec::new();
		let mut page = 1u32;
		loop {
			let url = format!(
				"{}/assets/{}/transactions?from={}&to={}&order=asc&count={}&page={}",
				self.base_url, asset_subject, from, to, PAGE_SIZE, page
			);
			let resp = self.req(&url).send().await?;
			if resp.status().as_u16() == 404 {
				break;
			}
			if !resp.status().is_success() {
				let status = resp.status().as_u16();
				let body = resp.text().await.unwrap_or_default();
				return Err(BlockfrostError::ApiError { status, url, body });
			}
			let body = resp.text().await?;
			let page_results: Vec<AssetTx> =
				serde_json::from_str(&body).map_err(|e| BlockfrostError::ApiError {
					status: 200,
					url,
					body: format!("decode error: {e} — response: {body}"),
				})?;
			let done = page_results.len() < PAGE_SIZE as usize;
			all.extend(page_results);
			if done {
				break;
			}
			page += 1;
		}
		Ok(all)
	}

	/// `GET /assets/{asset_subject}/transactions?to=…`  Returns all pages up to a block.
	pub async fn all_asset_transactions_to(
		&self,
		asset_subject: &str,
		to: u32,
	) -> Result<Vec<AssetTx>, BlockfrostError> {
		let mut all: Vec<AssetTx> = Vec::new();
		let mut page = 1u32;
		loop {
			let url = format!(
				"{}/assets/{}/transactions?to={}&order=asc&count={}&page={}",
				self.base_url, asset_subject, to, PAGE_SIZE, page
			);
			let resp = self.req(&url).send().await?;
			if resp.status().as_u16() == 404 {
				break;
			}
			if !resp.status().is_success() {
				let status = resp.status().as_u16();
				let body = resp.text().await.unwrap_or_default();
				return Err(BlockfrostError::ApiError { status, url, body });
			}
			let body = resp.text().await?;
			let page_results: Vec<AssetTx> =
				serde_json::from_str(&body).map_err(|e| BlockfrostError::ApiError {
					status: 200,
					url,
					body: format!("decode error: {e} — response: {body}"),
				})?;
			let done = page_results.len() < PAGE_SIZE as usize;
			all.extend(page_results);
			if done {
				break;
			}
			page += 1;
		}
		Ok(all)
	}
}
