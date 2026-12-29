//! Resolves the exit chains of stored leaves that lack one.
//!
//! A leaf is persisted as soon as the operation that produced it completes, without
//! its chain: resolving the chain costs an operator round trip, and an operation
//! that swaps often sends most of its new leaves straight back out, so the chains
//! of the ones that leave would be fetched and written for nothing. Fetching
//! afterwards pays that cost once, only for the leaves that stayed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use platform_utils::time::SystemTime;
use platform_utils::tokio::sync::Mutex;
use tracing::{trace, warn};

use crate::tree::{
    LeafPedigree, TreeNode, TreeNodeId, TreeService, TreeServiceError, assemble_exit_chains,
    chain_reaches_root,
};

/// Delay before a leaf whose chain the operators did not complete is tried again.
/// Doubles per consecutive failure up to [`MAX_RETRY_DELAY`].
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30 * 60);

/// Leaves whose chains are fetched, held and stored at a time. A chain carries a
/// node per level of the tree, each with its transactions, so the first pass over
/// a wallet with no chains stored yet would otherwise hold every one of them at
/// once. Bounds the id list one operator request carries as well. Tiny under
/// test, so an ordinary fixture spans several batches.
#[cfg(not(test))]
pub(super) const LEAVES_PER_FETCH: usize = 500;
#[cfg(test)]
pub(super) const LEAVES_PER_FETCH: usize = 2;

fn is_complete(pedigree: &LeafPedigree) -> bool {
    chain_reaches_root(&pedigree.leaf, &pedigree.ancestors)
}

#[derive(Clone, Copy)]
struct Backoff {
    retry_at: SystemTime,
    delay: Duration,
}

pub struct ExitChainResolver {
    tree_service: Arc<dyn TreeService>,
    /// Leaves the operators would not complete, held off until their retry time.
    /// Deliberately in memory only: a restart is a good moment to try again.
    backoff: Mutex<HashMap<TreeNodeId, Backoff>>,
}

impl ExitChainResolver {
    pub fn new(tree_service: Arc<dyn TreeService>) -> Self {
        Self {
            tree_service,
            backoff: Mutex::new(HashMap::new()),
        }
    }

    /// Resolves what is missing, once.
    ///
    /// Leaves the operators recently failed to complete stay backed off, so calling
    /// this in a loop does not turn into a retry storm.
    pub async fn resolve_missing_chains(&self) -> Result<(), TreeServiceError> {
        self.resolve(true).await
    }

    /// Resolves what is missing, once, asking about every leaf whatever its
    /// backoff. Trades a possibly redundant round trip for the guarantee that
    /// nothing stays unresolved merely because it is inside a retry delay.
    ///
    /// A leaf already inside its delay keeps the schedule it had, so however
    /// often this runs it cannot re-pace [`Self::resolve_missing_chains`].
    pub async fn resolve_all_missing_chains(&self) -> Result<(), TreeServiceError> {
        self.resolve(false).await
    }

    /// The nodes of `leaf_ids` with their ancestors, as the operators hold them.
    /// Stores the chains among them that changed, so that
    /// [`Self::stored_nodes_with_ancestors`] returns them when the operators
    /// cannot be reached.
    pub async fn fetch_nodes_with_ancestors(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<HashMap<TreeNodeId, TreeNode>, TreeServiceError> {
        let nodes: HashMap<TreeNodeId, TreeNode> = self
            .tree_service
            .fetch_nodes(leaf_ids, true)
            .await?
            .into_iter()
            .map(|node| (node.id.clone(), node))
            .collect();
        self.store_changed_chains(&nodes, leaf_ids).await;
        Ok(nodes)
    }

    /// The nodes of `leaf_ids` with their ancestors, as the wallet stored them.
    /// Their statuses are those of the last fetch.
    pub async fn stored_nodes_with_ancestors(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<HashMap<TreeNodeId, TreeNode>, TreeServiceError> {
        let stored = self.tree_service.load_exit_chains(leaf_ids).await?;
        Ok(stored
            .into_iter()
            .flat_map(|pedigree| std::iter::once(pedigree.leaf).chain(pedigree.ancestors))
            .map(|node| (node.id.clone(), node))
            .collect())
    }

    /// Stores each complete chain among `nodes` that differs from the stored
    /// one. Storing a chain announces a change of the exit state, so one that
    /// did not change is left alone.
    async fn store_changed_chains(
        &self,
        nodes: &HashMap<TreeNodeId, TreeNode>,
        leaf_ids: &[TreeNodeId],
    ) {
        let fetched: Vec<LeafPedigree> = assemble_exit_chains(nodes, leaf_ids)
            .into_iter()
            .filter(|pedigree| !pedigree.ancestors.is_empty() && is_complete(pedigree))
            .collect();
        if fetched.is_empty() {
            return;
        }
        let fetched_ids: Vec<TreeNodeId> = fetched.iter().map(|p| p.leaf.id.clone()).collect();
        let stored: HashMap<TreeNodeId, Vec<TreeNode>> =
            match self.tree_service.load_exit_chains(&fetched_ids).await {
                Ok(stored) => stored
                    .into_iter()
                    .map(|pedigree| (pedigree.leaf.id, pedigree.ancestors))
                    .collect(),
                Err(e) => {
                    warn!("Failed to read the stored exit chains: {e:?}");
                    return;
                }
            };
        let changed: Vec<LeafPedigree> = fetched
            .into_iter()
            .filter(|pedigree| stored.get(&pedigree.leaf.id) != Some(&pedigree.ancestors))
            .collect();
        if let Err(e) = self.tree_service.store_exit_chains(&changed).await {
            warn!("Failed to store the fetched exit chains: {e:?}");
        }
    }

    async fn resolve(&self, honor_backoff: bool) -> Result<(), TreeServiceError> {
        let missing = self.tree_service.leaves_missing_exit_chains().await?;
        self.retain_backoff(&missing.iter().cloned().collect())
            .await;
        if missing.is_empty() {
            return Ok(());
        }

        let now = SystemTime::now();
        let candidates = if honor_backoff {
            self.due_leaves(missing, now).await
        } else {
            missing
        };
        if candidates.is_empty() {
            return Ok(());
        }
        trace!("Resolving exit chains for {} leaves", candidates.len());

        // One `now` for the whole pass, so a leaf's retry time does not depend on
        // which batch it landed in.
        for batch in candidates.chunks(LEAVES_PER_FETCH) {
            self.resolve_batch(batch, now).await?;
        }
        Ok(())
    }

    /// Fetches one batch of chains, stores those that came back complete, and
    /// paces the rest.
    async fn resolve_batch(
        &self,
        candidates: &[TreeNodeId],
        now: SystemTime,
    ) -> Result<(), TreeServiceError> {
        let fetched = self
            .tree_service
            .fetch_pedigrees_from_operators(candidates)
            .await;
        let returned: HashSet<TreeNodeId> = fetched.iter().map(|p| p.leaf.id.clone()).collect();
        let (resolved, unresolved): (Vec<LeafPedigree>, Vec<LeafPedigree>) =
            fetched.into_iter().partition(is_complete);

        // Only a chain that spans the leaf is stored. The stores take a stored
        // chain as one that backs an exit, so a partial one would read as
        // exitable and build a set that cannot confirm. A partial one is also
        // nothing to announce: it leaves the leaf just as un-exitable as before,
        // and comes back byte-identical on every retry until the operators fill
        // it in.
        self.tree_service.store_exit_chains(&resolved).await?;

        // A candidate the operators left out of their response came back in no
        // pedigree at all, so it needs its backoff recorded from `candidates`.
        // Otherwise nothing paces a leaf they never answer about, and a fetch
        // that fails outright, which yields no pedigrees, would pace nothing.
        let failed: Vec<TreeNodeId> = unresolved
            .iter()
            .map(|pedigree| pedigree.leaf.id.clone())
            .chain(
                candidates
                    .iter()
                    .filter(|leaf_id| !returned.contains(leaf_id))
                    .cloned(),
            )
            .collect();

        self.record_outcomes(&resolved, &failed, now).await;
        Ok(())
    }

    /// The leaves worth asking the operators about now: everything except those
    /// still inside the retry delay a previous failure earned them.
    async fn due_leaves(&self, missing: Vec<TreeNodeId>, now: SystemTime) -> Vec<TreeNodeId> {
        let backoff = self.backoff.lock().await;
        missing
            .into_iter()
            .filter(|leaf_id| {
                backoff
                    .get(leaf_id)
                    .is_none_or(|entry| now >= entry.retry_at)
            })
            .collect()
    }

    /// Clears the backoff of leaves that resolved and extends it for those that
    /// did not, so a chain the operators cannot complete is not retried on every
    /// pass.
    async fn record_outcomes(
        &self,
        resolved: &[LeafPedigree],
        failed: &[TreeNodeId],
        now: SystemTime,
    ) {
        let mut backoff = self.backoff.lock().await;
        for pedigree in resolved {
            backoff.remove(&pedigree.leaf.id);
        }
        for leaf_id in failed {
            // A leaf still inside its delay was only reached by a pass that
            // ignored the backoff. Leaving its schedule alone is what stops the
            // delay growing with how often such a pass is run rather than with
            // how long the leaf has actually been failing.
            if backoff
                .get(leaf_id)
                .is_some_and(|entry| now < entry.retry_at)
            {
                continue;
            }
            let delay = backoff.get(leaf_id).map_or(INITIAL_RETRY_DELAY, |entry| {
                entry.delay.saturating_mul(2).min(MAX_RETRY_DELAY)
            });
            backoff.insert(
                leaf_id.clone(),
                Backoff {
                    retry_at: now.checked_add(delay).unwrap_or(now),
                    delay,
                },
            );
        }
    }

    /// Drops the backoff of leaves that are no longer stored, so a wallet that keeps
    /// spending does not accumulate entries for ids it will never see again.
    async fn retain_backoff(&self, present: &HashSet<TreeNodeId>) {
        let mut backoff = self.backoff.lock().await;
        backoff.retain(|leaf_id, _| present.contains(leaf_id));
    }
}

#[cfg(test)]
mod tests;
