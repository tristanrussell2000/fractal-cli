//! A cap on how many reads one command has in flight at once.
//!
//! Each ADT request holds a dialog work process for as long as it runs, so a
//! command that fans out shares the system with everyone else only if the
//! fan-out is bounded. The cap sits at the request, so the code above it can
//! start every read it needs at once.

use tokio::sync::Semaphore;

use super::client::{SapClient, SapClientError};

const READS_IN_FLIGHT: usize = 4;

pub(super) struct ReadLimit(Semaphore);

impl ReadLimit {
    pub(super) fn new() -> Self {
        Self(Semaphore::new(READS_IN_FLIGHT))
    }

    /// One GET, waiting for a free slot first.
    pub(super) async fn get_text(
        &self,
        sap: &SapClient,
        uri: &str,
        query: &[(&str, &str)],
    ) -> Result<String, SapClientError> {
        // The semaphore is never closed, so a permit always arrives.
        let _permit = self.0.acquire().await.ok();
        sap.get_text_with_query(uri, query).await
    }
}
