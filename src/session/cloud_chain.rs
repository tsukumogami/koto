//! The cloud backend's bucket as the chain read's [`ChainBucket`]: one
//! listing page and one ranged GET, each a single request.

use super::{listing_error, CloudBackend};
use crate::session::chain_source::{ChainBucket, ChainPage};
use crate::session::continues_bucket::BucketReads;
use crate::session::hierarchy::UncheckedError;
use crate::session::pin::BucketError;

impl ChainBucket for CloudBackend {
    fn list_page(&self, prefix: &str, token: Option<&str>) -> Result<ChainPage, UncheckedError> {
        let (page, _) = self
            .bucket
            .list_page(
                prefix.to_string(),
                None,
                token.map(str::to_string),
                None,
                None,
            )
            .map_err(|e| match listing_error(&e) {
                BucketError::Unreachable => UncheckedError::Unreachable,
                BucketError::Unparseable => UncheckedError::Unparseable,
            })?;
        Ok(ChainPage {
            objects: page.contents.into_iter().map(|o| (o.key, o.size)).collect(),
            next: page.next_continuation_token,
        })
    }

    fn get(&self, key: &str, max: u64) -> Result<Option<Vec<u8>>, UncheckedError> {
        // The ranged GET the bucket walk makes, which takes at most one
        // byte past `max`.
        BucketReads::get(self, key, usize::try_from(max).unwrap_or(usize::MAX))
    }
}
