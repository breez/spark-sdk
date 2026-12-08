use std::{collections::HashMap, sync::Arc};

use tracing::{error, info, trace};

use crate::{
    Network,
    core::{current_sequence, enforce_timelock, next_sequence},
    operator::{
        OperatorPool,
        rpc::{
            QueryNodesPaginatedRequest,
            spark::{
                DecrementRefundTimelockSigningJob, GetSigningCommitmentsRequest, RenewLeafRequest,
                RenewNodeTimelockSigningJob, RenewNodeZeroTimelockSigningJob,
                RenewRefundTimelockSigningJob, TreeNodeIds, query_nodes_request::Source,
                renew_leaf_request::SigningJobs, renew_leaf_response::RenewResult,
            },
        },
    },
    services::{ServiceError, map_signing_nonce_commitments},
    signer::{LeafSigningKey, SparkSigner},
    tree::{LeafPedigree, TreeNode, TreeNodeId, assemble_exit_chains},
    utils::{
        fee_ladder::{LADDER_RUNG_TABLE_VERSION, direct_node_ladder_txs},
        signing_job::{SigningJob, SigningJobType, sign_signing_jobs},
        transactions::{
            NodeTransactions, RefundTransactions, create_decremented_timelock_node_txs,
            create_initial_timelock_node_txs, create_initial_timelock_refund_txs,
            create_refund_txs, create_zero_timelock_node_txs, first_output,
        },
    },
};
use bitcoin::secp256k1::PublicKey;
use frost_secp256k1_tr::{Identifier, round1::SigningCommitments};
use std::collections::BTreeMap;

/// The `renew_leaf` arm a leaf due a renewal takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenewalArm {
    /// Re-signs only the refunds, one interval lower.
    DecrementRefund,
    /// Extends a node tx at timelock 0 and resets the refund.
    ZeroTimelock,
    /// Re-splits from the parent and resets both node and refund.
    Node,
    /// Decrements the node tx from the parent and resets the refund.
    Refund,
}

impl RenewalArm {
    fn for_leaf(leaf: &TreeNode) -> Self {
        if leaf.renews_by_refund_decrement() {
            Self::DecrementRefund
        } else if leaf.is_zero_timelock() {
            Self::ZeroTimelock
        } else if leaf.needs_node_tx_renewed() {
            Self::Node
        } else {
            Self::Refund
        }
    }

    fn builds_on_parent(self) -> bool {
        matches!(self, Self::Node | Self::Refund)
    }
}

/// A leaf to check for renewal: its chain and the key it is held under.
#[derive(Debug)]
pub struct RenewalCandidate {
    pub pedigree: LeafPedigree,
    pub signing_key: LeafSigningKey,
}

pub struct TimelockManager {
    spark_signer: Arc<dyn SparkSigner>,
    network: Network,
    operator_pool: Arc<OperatorPool>,
    /// Whether a refund-timelock renewal signs a fee ladder for the leaf's
    /// direct node tx, so the watchtower can pay the fee the mempool needs when
    /// it broadcasts that tx to defend the leaf.
    fee_ladder_enabled: bool,
}

impl TimelockManager {
    pub fn new(
        spark_signer: Arc<dyn SparkSigner>,
        network: Network,
        operator_pool: Arc<OperatorPool>,
        fee_ladder_enabled: bool,
    ) -> Self {
        Self {
            spark_signer,
            network,
            operator_pool,
            fee_ladder_enabled,
        }
    }

    /// One set of operator commitments per job, not tied to a node.
    async fn get_signing_commitments_by_count(
        &self,
        signing_jobs_count: usize,
    ) -> Result<Vec<BTreeMap<Identifier, SigningCommitments>>, ServiceError> {
        let node_id_count = u32::try_from(signing_jobs_count)
            .map_err(|_| ServiceError::InvalidInput("too many signing jobs".to_string()))?;
        let commitments = self
            .operator_pool
            .get_coordinator()
            .client
            .get_signing_commitments(GetSigningCommitmentsRequest {
                node_ids: Vec::new(),
                count: 1,
                node_id_count,
            })
            .await?
            .signing_commitments
            .iter()
            .map(|sc| map_signing_nonce_commitments(&sc.signing_nonce_commitments))
            .collect::<Result<Vec<_>, _>>()?;
        // Each job takes the commitments at its own index.
        if commitments.len() != signing_jobs_count {
            return Err(ServiceError::Generic(format!(
                "Expected {signing_jobs_count} signing commitments, got {}",
                commitments.len()
            )));
        }
        Ok(commitments)
    }

    async fn get_signing_commitments_for_jobs(
        &self,
        node_id: &TreeNodeId,
        signing_jobs_count: usize,
    ) -> Result<Vec<BTreeMap<Identifier, SigningCommitments>>, ServiceError> {
        let signing_commitments = self
            .operator_pool
            .get_coordinator()
            .client
            .get_signing_commitments(GetSigningCommitmentsRequest {
                node_ids: vec![node_id.to_string()],
                count: u32::try_from(signing_jobs_count).unwrap_or(u32::MAX),
                node_id_count: 0,
            })
            .await?
            .signing_commitments
            .iter()
            .map(|sc| map_signing_nonce_commitments(&sc.signing_nonce_commitments))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(signing_commitments)
    }

    /// The public key of `signing_key`, from the signer and never from persisted
    /// tree data: the renewed refund pays to this key, so a coordinator that lied
    /// about the stored keyshare pubkey could otherwise steer the exit refund to a
    /// key it controls.
    async fn signing_public_key(
        &self,
        signing_key: &LeafSigningKey,
    ) -> Result<PublicKey, ServiceError> {
        Ok(self
            .spark_signer
            .get_public_key_for_leaf(&signing_key.derived_from)
            .await?)
    }

    /// Renews each leaf whose refund timelock is expiring or that is returned,
    /// signing with the key it is held under and paying the new refunds to that
    /// key. Every leaf comes back with its chain: as it arrived if not renewed,
    /// otherwise rebuilt from its ancestors plus the new split node the
    /// coordinator returns. A parent missing from the stored chain is fetched
    /// from the operators.
    pub async fn check_renew_nodes(
        &self,
        candidates: Vec<RenewalCandidate>,
    ) -> Result<Vec<LeafPedigree>, ServiceError> {
        trace!("Checking renew nodes: {:?}", candidates);
        let mut ready = Vec::new();
        let mut renewable = Vec::new();
        for candidate in candidates {
            if candidate.pedigree.leaf.needs_renewal()? {
                renewable.push(candidate);
            } else {
                ready.push(candidate.pedigree);
            }
        }

        if renewable.is_empty() {
            return Ok(ready);
        }

        let fetched = self.fetch_missing_renewal_parents(&renewable).await?;
        let renew_futures = renewable.iter().map(|candidate| {
            self.renew_pedigree(&candidate.pedigree, &candidate.signing_key, &fetched)
        });
        // One leaf the operators will not renew does not fail the batch: it is
        // kept as it arrived and tried again on the next pass.
        let renew_results = futures::future::join_all(renew_futures).await;
        for (candidate, result) in renewable.into_iter().zip(renew_results) {
            match result {
                Ok(renewed) => ready.push(renewed),
                Err(e) => {
                    error!(
                        "Timelock renewal failed for leaf {}, keeping it unrenewed for the next pass: {e:?}",
                        candidate.pedigree.leaf.id
                    );
                    ready.push(candidate.pedigree);
                }
            }
        }
        Ok(ready)
    }

    /// Fetches the ancestors of every leaf about to be renewed whose stored chain does
    /// not already carry its parent, in a single query. Batched rather than resolved
    /// per leaf: the leaves in a wallet tend to age together, so a query each would
    /// multiply an operation's round trips by the number of timelocks coming due at
    /// once. Returns an empty map when every parent is already stored, which is the
    /// usual case and costs no call at all.
    async fn fetch_missing_renewal_parents(
        &self,
        renewable: &[RenewalCandidate],
    ) -> Result<HashMap<TreeNodeId, TreeNode>, ServiceError> {
        let node_ids: Vec<String> = renewable
            .iter()
            .map(|candidate| &candidate.pedigree)
            .filter(|pedigree| RenewalArm::for_leaf(&pedigree.leaf).builds_on_parent())
            .filter(|pedigree| match &pedigree.leaf.parent_node_id {
                Some(parent_id) => !pedigree.ancestors.iter().any(|a| &a.id == parent_id),
                None => false,
            })
            .map(|pedigree| pedigree.leaf.id.to_string())
            .collect();
        if node_ids.is_empty() {
            return Ok(HashMap::new());
        }
        trace!(
            "Fetching renewal parents for {} leaves whose stored chain lacks one",
            node_ids.len()
        );

        let result = self
            .operator_pool
            .get_coordinator()
            .client
            .query_nodes_paginated(
                QueryNodesPaginatedRequest {
                    source: Some(Source::NodeIds(TreeNodeIds { node_ids })),
                    include_parents: true,
                    network: self.network.to_proto_network().into(),
                    ..Default::default()
                },
                None,
            )
            .await?;
        let mut nodes = HashMap::new();
        for (_id, node) in result.items {
            let node: TreeNode = node.try_into()?;
            nodes.insert(node.id.clone(), node);
        }
        Ok(nodes)
    }

    /// Renews one leaf and rebuilds its pedigree in memory. The renewal may reparent
    /// the leaf onto a new split node (returned by the coordinator); the rest of the
    /// chain is unchanged and comes from the pedigree the leaf arrived with.
    async fn renew_pedigree(
        &self,
        pedigree: &LeafPedigree,
        signing_key: &LeafSigningKey,
        fetched: &HashMap<TreeNodeId, TreeNode>,
    ) -> Result<LeafPedigree, ServiceError> {
        let leaf = &pedigree.leaf;
        let mut nodes: HashMap<TreeNodeId, TreeNode> = pedigree
            .ancestors
            .iter()
            .map(|a| (a.id.clone(), a.clone()))
            .collect();

        let (renewed_leaf, split_node) = match RenewalArm::for_leaf(leaf) {
            RenewalArm::DecrementRefund => Box::pin(self.decrement_refund(leaf, signing_key)).await?,
            RenewalArm::ZeroTimelock => Box::pin(self.renew_zero_timelock(leaf, signing_key)).await?,
            RenewalArm::Node => {
                let parent = Self::resolve_renewal_parent(leaf, &mut nodes, fetched)?;
                Box::pin(self.renew_node(leaf, signing_key, &parent)).await?
            }
            RenewalArm::Refund => {
                let parent = Self::resolve_renewal_parent(leaf, &mut nodes, fetched)?;
                Box::pin(self.renew_refund(leaf, signing_key, &parent)).await?
            }
        };

        // The coordinator returns these, and the renewed leaf goes straight to
        // the pool. Failing here keeps the leaf as it was for the next pass.
        for node in std::iter::once(&renewed_leaf).chain(split_node.as_ref()) {
            if let Some(defect) = node.malformed_tx() {
                return Err(ServiceError::ValidationError(format!(
                    "renewal of leaf {} returned node {} whose {defect}",
                    leaf.id, node.id
                )));
            }
        }
        if let Some(split_node) = split_node {
            nodes.insert(split_node.id.clone(), split_node);
        }
        nodes.insert(renewed_leaf.id.clone(), renewed_leaf.clone());
        assemble_exit_chains(&nodes, std::slice::from_ref(&renewed_leaf.id))
            .pop()
            .ok_or_else(|| {
                ServiceError::Generic(format!(
                    "Failed to rebuild chain for node {}",
                    renewed_leaf.id
                ))
            })
    }

    /// Resolves the parent whose `node_tx` a non-zero-timelock renewal builds on.
    /// It is normally already in the pedigree; when the stored chain is incomplete
    /// (e.g. a leaf claimed while the coordinator was unreachable) it comes from the
    /// batch fetched up front, whose chain is walked in so the pedigree rebuilt after
    /// the renewal is complete too. Errors only if the parent is in neither.
    fn resolve_renewal_parent(
        leaf: &TreeNode,
        nodes: &mut HashMap<TreeNodeId, TreeNode>,
        fetched: &HashMap<TreeNodeId, TreeNode>,
    ) -> Result<TreeNode, ServiceError> {
        let parent_id = leaf
            .parent_node_id
            .clone()
            .ok_or_else(|| ServiceError::Generic(format!("Node {} has no parent node", leaf.id)))?;
        if !nodes.contains_key(&parent_id) {
            // Only this leaf's own line, not every node the batch returned.
            let mut current = Some(parent_id.clone());
            while let Some(id) = current.take() {
                if nodes.contains_key(&id) {
                    break;
                }
                let Some(ancestor) = fetched.get(&id) else {
                    break;
                };
                current.clone_from(&ancestor.parent_node_id);
                nodes.insert(id, ancestor.clone());
            }
        }
        nodes.get(&parent_id).cloned().ok_or_else(|| {
            ServiceError::Generic(format!("Parent node not found for node {}", leaf.id))
        })
    }

    #[expect(clippy::too_many_lines)]
    async fn renew_node(
        &self,
        node: &TreeNode,
        signing_key: &LeafSigningKey,
        parent_node: &TreeNode,
    ) -> Result<(TreeNode, Option<TreeNode>), ServiceError> {
        info!("Renewing node: {:?}", node.id);
        let mut signing_jobs = Vec::new();

        let signing_public_key = self.signing_public_key(signing_key).await?;

        let parent_node_tx = &parent_node.node_tx;

        let NodeTransactions {
            cpfp_tx: cpfp_split_node_tx,
            direct_tx: direct_split_node_tx,
        } = create_zero_timelock_node_txs(parent_node_tx)?;

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::CpfpSplitNode,
            node_id: node.id.clone(),
            tx: cpfp_split_node_tx.clone(),
            parent_tx_out: first_output(parent_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::DirectSplitNode,
            node_id: node.id.clone(),
            tx: direct_split_node_tx.clone(),
            parent_tx_out: first_output(parent_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        let NodeTransactions {
            cpfp_tx: cpfp_node_tx,
            direct_tx: direct_node_tx,
        } = create_initial_timelock_node_txs(&cpfp_split_node_tx)?;

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::CpfpNode,
            node_id: node.id.clone(),
            tx: cpfp_node_tx.clone(),
            parent_tx_out: first_output(&cpfp_split_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::DirectNode,
            node_id: node.id.clone(),
            tx: direct_node_tx.clone(),
            parent_tx_out: first_output(&cpfp_split_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        let RefundTransactions {
            cpfp_tx: cpfp_refund_tx,
            direct_tx: direct_refund_tx,
            direct_from_cpfp_tx: direct_from_cpfp_refund_tx,
        } = create_initial_timelock_refund_txs(
            &cpfp_node_tx,
            Some(&direct_node_tx),
            &signing_public_key,
            self.network,
        )?;

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::CpfpRefund,
            node_id: node.id.clone(),
            tx: cpfp_refund_tx,
            parent_tx_out: first_output(&cpfp_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        if let Some(direct_refund_tx) = direct_refund_tx {
            signing_jobs.push(SigningJob {
                job_type: SigningJobType::DirectRefund,
                node_id: node.id.clone(),
                tx: direct_refund_tx.clone(),
                parent_tx_out: first_output(&direct_node_tx)?.clone(),
                signing_public_key,
                verifying_public_key: node.verifying_public_key,
            });
        }

        if let Some(direct_from_cpfp_refund_tx) = direct_from_cpfp_refund_tx {
            signing_jobs.push(SigningJob {
                job_type: SigningJobType::DirectFromCpfpRefund,
                node_id: node.id.clone(),
                tx: direct_from_cpfp_refund_tx,
                parent_tx_out: first_output(&cpfp_node_tx)?.clone(),
                signing_public_key,
                verifying_public_key: node.verifying_public_key,
            });
        }

        let signing_commitments = self
            .get_signing_commitments_for_jobs(&node.id, signing_jobs.len())
            .await?;

        let signed_jobs = sign_signing_jobs(
            &self.spark_signer,
            signing_key,
            signing_jobs,
            signing_commitments,
            self.network,
        )
        .await?;

        let idempotency_key = node
            .refund_tx
            .as_ref()
            .map(|tx| tx.compute_txid().to_string());

        let response = Box::pin(self
            .operator_pool
            .get_coordinator()
            .client
            .renew_leaf(
                RenewLeafRequest {
                    delegation_path: None,
                    leaf_id: node.id.to_string(),
                    signing_jobs: Some(SigningJobs::RenewNodeTimelockSigningJob(
                        RenewNodeTimelockSigningJob {
                            split_node_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpSplitNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            split_node_direct_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectSplitNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            node_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_node_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_from_cpfp_refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectFromCpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_node_ladder_signing_jobs: Vec::new(),
                            direct_node_ladder_rung_table_version: 0,
                        },
                    )),
                },
                idempotency_key,
            ))
            .await?;

        let Some(RenewResult::RenewNodeTimelockResult(renew_result)) = response.renew_result else {
            return Err(ServiceError::Generic(
                "Expected renew node timelock response".to_string(),
            ));
        };

        // The renewal re-splits from the parent, so the response carries the new
        // split node the leaf is now parented onto.
        let node = renew_result
            .node
            .ok_or(ServiceError::Generic(
                "Expected a node in response".to_string(),
            ))?
            .try_into()?;
        let split_node = renew_result.split_node.map(TryInto::try_into).transpose()?;
        Ok((node, split_node))
    }

    #[expect(clippy::too_many_lines)]
    async fn renew_refund(
        &self,
        node: &TreeNode,
        signing_key: &LeafSigningKey,
        parent_node: &TreeNode,
    ) -> Result<(TreeNode, Option<TreeNode>), ServiceError> {
        info!("Renewing refund: {:?}", node.id);
        let mut signing_jobs = Vec::new();

        let signing_public_key = self.signing_public_key(signing_key).await?;

        let parent_node_tx = &parent_node.node_tx;
        let node_tx = &node.node_tx;

        let NodeTransactions {
            cpfp_tx: cpfp_node_tx,
            direct_tx: direct_node_tx,
        } = create_decremented_timelock_node_txs(parent_node_tx, node_tx)?;

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::CpfpNode,
            node_id: node.id.clone(),
            tx: cpfp_node_tx.clone(),
            parent_tx_out: first_output(parent_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::DirectNode,
            node_id: node.id.clone(),
            tx: direct_node_tx.clone(),
            parent_tx_out: first_output(parent_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        if self.fee_ladder_enabled {
            let parent_tx_out = first_output(parent_node_tx)?;
            let script_pubkey = &first_output(&direct_node_tx)?.script_pubkey;
            for rung in
                direct_node_ladder_txs(&direct_node_tx, script_pubkey, parent_tx_out.value.to_sat())
            {
                signing_jobs.push(SigningJob {
                    job_type: SigningJobType::DirectNodeLadderRung,
                    node_id: node.id.clone(),
                    tx: rung,
                    parent_tx_out: parent_tx_out.clone(),
                    signing_public_key,
                    verifying_public_key: node.verifying_public_key,
                });
            }
        }

        let RefundTransactions {
            cpfp_tx: cpfp_refund_tx,
            direct_tx: direct_refund_tx,
            direct_from_cpfp_tx: direct_from_cpfp_refund_tx,
        } = create_initial_timelock_refund_txs(
            &cpfp_node_tx,
            Some(&direct_node_tx),
            &signing_public_key,
            self.network,
        )?;

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::CpfpRefund,
            node_id: node.id.clone(),
            tx: cpfp_refund_tx,
            parent_tx_out: first_output(&cpfp_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        if let Some(direct_refund_tx) = direct_refund_tx {
            signing_jobs.push(SigningJob {
                job_type: SigningJobType::DirectRefund,
                node_id: node.id.clone(),
                tx: direct_refund_tx.clone(),
                parent_tx_out: first_output(&direct_node_tx)?.clone(),
                signing_public_key,
                verifying_public_key: node.verifying_public_key,
            });
        }

        if let Some(direct_from_cpfp_refund_tx) = direct_from_cpfp_refund_tx {
            signing_jobs.push(SigningJob {
                job_type: SigningJobType::DirectFromCpfpRefund,
                node_id: node.id.clone(),
                tx: direct_from_cpfp_refund_tx,
                parent_tx_out: first_output(&cpfp_node_tx)?.clone(),
                signing_public_key,
                verifying_public_key: node.verifying_public_key,
            });
        }

        // One commitment set per job, in a single call however many rungs there are.
        let signing_commitments = self
            .get_signing_commitments_by_count(signing_jobs.len())
            .await?;

        let signed_jobs = sign_signing_jobs(
            &self.spark_signer,
            signing_key,
            signing_jobs,
            signing_commitments,
            self.network,
        )
        .await?;

        let ladder_jobs = signed_jobs
            .iter()
            .filter(|j| j.job_type == SigningJobType::DirectNodeLadderRung)
            .map(|j| j.signed_tx.as_ref().try_into())
            .collect::<Result<Vec<_>, _>>()?;
        let direct_node_ladder_rung_table_version = if ladder_jobs.is_empty() {
            0
        } else {
            LADDER_RUNG_TABLE_VERSION
        };

        let idempotency_key = node
            .refund_tx
            .as_ref()
            .map(|tx| tx.compute_txid().to_string());

        let response = Box::pin(self
            .operator_pool
            .get_coordinator()
            .client
            .renew_leaf(
                RenewLeafRequest {
                    delegation_path: None,
                    leaf_id: node.id.to_string(),
                    signing_jobs: Some(SigningJobs::RenewRefundTimelockSigningJob(
                        RenewRefundTimelockSigningJob {
                            node_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_node_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_from_cpfp_refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectFromCpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_node_ladder_signing_jobs: ladder_jobs,
                            direct_node_ladder_rung_table_version,
                        },
                    )),
                },
                idempotency_key,
            ))
            .await?;

        let Some(RenewResult::RenewRefundTimelockResult(renew_result)) = response.renew_result
        else {
            return Err(ServiceError::Generic(
                "Expected renew node timelock response".to_string(),
            ));
        };

        // A refund-only renewal keeps the leaf under the same parent, so there is no
        // new split node.
        let node = renew_result
            .node
            .ok_or(ServiceError::Generic(
                "Expected a node in response".to_string(),
            ))?
            .try_into()?;
        Ok((node, None))
    }

    /// Re-signs a returned leaf's refunds one timelock interval lower, on the same
    /// node transactions, so they mature before the refund the returned transfer
    /// left signed.
    async fn decrement_refund(
        &self,
        node: &TreeNode,
        signing_key: &LeafSigningKey,
    ) -> Result<(TreeNode, Option<TreeNode>), ServiceError> {
        info!("Decrementing refund: {:?}", node.id);
        let signing_public_key = self.signing_public_key(signing_key).await?;
        let signing_jobs = decrement_refund_signing_jobs(node, signing_public_key, self.network)?;

        let signing_commitments = self
            .get_signing_commitments_for_jobs(&node.id, signing_jobs.len())
            .await?;

        let signed_jobs = sign_signing_jobs(
            &self.spark_signer,
            signing_key,
            signing_jobs,
            signing_commitments,
            self.network,
        )
        .await?;

        let idempotency_key = node
            .refund_tx
            .as_ref()
            .map(|tx| tx.compute_txid().to_string());

        let response = Box::pin(self
            .operator_pool
            .get_coordinator()
            .client
            .renew_leaf(
                RenewLeafRequest {
                    delegation_path: None,
                    leaf_id: node.id.to_string(),
                    signing_jobs: Some(SigningJobs::DecrementRefundTimelockSigningJob(
                        DecrementRefundTimelockSigningJob {
                            refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_from_cpfp_refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectFromCpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                        },
                    )),
                },
                idempotency_key,
            ))
            .await?;

        let Some(RenewResult::DecrementRefundTimelockResult(renew_result)) = response.renew_result
        else {
            return Err(ServiceError::Generic(
                "Expected decrement refund timelock response".to_string(),
            ));
        };

        // The node transactions are untouched, so the leaf keeps its parent.
        let node = renew_result
            .node
            .ok_or(ServiceError::Generic(
                "Expected a node in response".to_string(),
            ))?
            .try_into()?;
        Ok((node, None))
    }

    #[expect(clippy::too_many_lines)]
    pub async fn renew_zero_timelock(
        &self,
        node: &TreeNode,
        signing_key: &LeafSigningKey,
    ) -> Result<(TreeNode, Option<TreeNode>), ServiceError> {
        info!("Renewing zero timelock: {:?}", node.id);
        let mut signing_jobs = Vec::new();

        let signing_public_key = self.signing_public_key(signing_key).await?;

        let node_tx = &node.node_tx;

        let NodeTransactions {
            cpfp_tx: cpfp_node_tx,
            direct_tx: direct_node_tx,
        } = create_zero_timelock_node_txs(node_tx)?;

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::CpfpNode,
            node_id: node.id.clone(),
            tx: cpfp_node_tx.clone(),
            parent_tx_out: first_output(node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::DirectNode,
            node_id: node.id.clone(),
            tx: direct_node_tx.clone(),
            parent_tx_out: first_output(node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        let RefundTransactions {
            cpfp_tx: cpfp_refund_tx,
            direct_from_cpfp_tx: direct_from_cpfp_refund_tx,
            ..
        } = create_initial_timelock_refund_txs(
            &cpfp_node_tx,
            Some(&direct_node_tx),
            &signing_public_key,
            self.network,
        )?;

        signing_jobs.push(SigningJob {
            job_type: SigningJobType::CpfpRefund,
            node_id: node.id.clone(),
            tx: cpfp_refund_tx,
            parent_tx_out: first_output(&cpfp_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });

        if let Some(direct_from_cpfp_refund_tx) = direct_from_cpfp_refund_tx {
            signing_jobs.push(SigningJob {
                job_type: SigningJobType::DirectFromCpfpRefund,
                node_id: node.id.clone(),
                tx: direct_from_cpfp_refund_tx,
                parent_tx_out: first_output(&cpfp_node_tx)?.clone(),
                signing_public_key,
                verifying_public_key: node.verifying_public_key,
            });
        }

        let signing_commitments = self
            .get_signing_commitments_for_jobs(&node.id, signing_jobs.len())
            .await?;

        let signed_jobs = sign_signing_jobs(
            &self.spark_signer,
            signing_key,
            signing_jobs,
            signing_commitments,
            self.network,
        )
        .await?;

        let idempotency_key = node
            .refund_tx
            .as_ref()
            .map(|tx| tx.compute_txid().to_string());

        let response = Box::pin(self
            .operator_pool
            .get_coordinator()
            .client
            .renew_leaf(
                RenewLeafRequest {
                    delegation_path: None,
                    leaf_id: node.id.to_string(),
                    signing_jobs: Some(SigningJobs::RenewNodeZeroTimelockSigningJob(
                        RenewNodeZeroTimelockSigningJob {
                            node_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::CpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_node_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectNode)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_from_cpfp_refund_tx_signing_job: signed_jobs
                                .iter()
                                .find(|j| j.job_type == SigningJobType::DirectFromCpfpRefund)
                                .map(|j| j.signed_tx.as_ref().try_into())
                                .transpose()?,
                            direct_node_ladder_signing_jobs: Vec::new(),
                            direct_node_ladder_rung_table_version: 0,
                        },
                    )),
                },
                idempotency_key,
            ))
            .await?;

        let Some(RenewResult::RenewNodeZeroTimelockResult(renew_result)) = response.renew_result
        else {
            return Err(ServiceError::Generic(
                "Expected renew node timelock response".to_string(),
            ));
        };

        let node = renew_result
            .node
            .ok_or(ServiceError::Generic(
                "Expected a node in response".to_string(),
            ))?
            .try_into()?;
        let split_node = renew_result.split_node.map(TryInto::try_into).transpose()?;
        Ok((node, split_node))
    }
}

/// The refunds a returned leaf's decrement re-signs: each one it already has,
/// on the same node transactions, at the interval boundary at or below one
/// interval lower. That boundary is what the operators expect, and for an
/// unaligned refund it is not just one interval lower.
fn decrement_refund_signing_jobs(
    node: &TreeNode,
    signing_public_key: PublicKey,
    network: Network,
) -> Result<Vec<SigningJob>, ServiceError> {
    let node_tx = &node.node_tx;
    let refund_sequence = node
        .refund_tx
        .as_ref()
        .and_then(|tx| tx.input.first())
        .map(|input| input.sequence)
        .ok_or_else(|| {
            ServiceError::ValidationError(format!("Node {} has no refund tx input", node.id))
        })?;
    let (cpfp_sequence, direct_sequence) = next_sequence(refund_sequence)
        .and_then(|(next, _)| current_sequence(enforce_timelock(next)))
        .ok_or_else(|| {
            ServiceError::ValidationError(format!(
                "Node {} refund timelock {:#x} cannot be decremented",
                node.id,
                refund_sequence.to_consensus_u32()
            ))
        })?;
    let direct_node_tx = match (&node.direct_refund_tx, &node.direct_tx) {
        (None, _) => None,
        (Some(_), Some(direct_tx)) => Some(direct_tx),
        (Some(_), None) => {
            return Err(ServiceError::ValidationError(format!(
                "Node {} has a direct refund tx but no direct tx",
                node.id
            )));
        }
    };

    let RefundTransactions {
        cpfp_tx: cpfp_refund_tx,
        direct_tx: direct_refund_tx,
        direct_from_cpfp_tx: direct_from_cpfp_refund_tx,
    } = create_refund_txs(
        node_tx,
        direct_node_tx,
        cpfp_sequence,
        direct_sequence,
        &signing_public_key,
        network,
    )?;

    let mut signing_jobs = vec![SigningJob {
        job_type: SigningJobType::CpfpRefund,
        node_id: node.id.clone(),
        tx: cpfp_refund_tx,
        parent_tx_out: first_output(node_tx)?.clone(),
        signing_public_key,
        verifying_public_key: node.verifying_public_key,
    }];

    if let (Some(direct_refund_tx), Some(direct_node_tx)) = (direct_refund_tx, direct_node_tx) {
        signing_jobs.push(SigningJob {
            job_type: SigningJobType::DirectRefund,
            node_id: node.id.clone(),
            tx: direct_refund_tx,
            parent_tx_out: first_output(direct_node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });
    }

    if let Some(direct_from_cpfp_refund_tx) = direct_from_cpfp_refund_tx
        && node.direct_from_cpfp_refund_tx.is_some()
    {
        signing_jobs.push(SigningJob {
            job_type: SigningJobType::DirectFromCpfpRefund,
            node_id: node.id.clone(),
            tx: direct_from_cpfp_refund_tx,
            parent_tx_out: first_output(node_tx)?.clone(),
            signing_public_key,
            verifying_public_key: node.verifying_public_key,
        });
    }

    Ok(signing_jobs)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use macros::async_test_all;

    use bitcoin::{OutPoint, Sequence, Transaction};

    use super::{RenewalArm, RenewalCandidate, TimelockManager, decrement_refund_signing_jobs};
    use crate::Network;
    use crate::operator::testing::unroutable_operator_pool;
    use crate::signer::{LeafSigningKey, SparkSigner, SparkSignerAdapter, create_test_signer};
    use crate::tree::tests::create_test_leaf_held_under;
    use crate::tree::{LeafPedigree, TreeNode, TreeNodeId, TreeNodeStatus};
    use crate::utils::{signing_job::SigningJobType, transactions::is_ephemeral_anchor_output};

    async fn timelock_manager() -> (TimelockManager, Arc<dyn SparkSigner>) {
        let signer: Arc<dyn SparkSigner> =
            Arc::new(SparkSignerAdapter::new(Arc::new(create_test_signer())));
        let manager = TimelockManager::new(
            Arc::clone(&signer),
            Network::Regtest,
            unroutable_operator_pool(&signer).await,
            false,
        );
        (manager, signer)
    }

    /// A renewal pays its refunds to the public key of the key the leaf is held
    /// under, as the signer derives it, not to the key derived from the node id.
    #[async_test_all]
    async fn a_renewal_pays_the_key_the_leaf_is_held_under() {
        let (manager, signer) = timelock_manager().await;
        let held_under = TreeNodeId::generate();

        let refund_key = manager
            .signing_public_key(&LeafSigningKey {
                derived_from: held_under.clone(),
            })
            .await
            .unwrap();

        assert_eq!(
            refund_key,
            signer.get_public_key_for_leaf(&held_under).await.unwrap()
        );
        assert_ne!(
            refund_key,
            signer
                .get_public_key_for_leaf(&"leaf".parse().unwrap())
                .await
                .unwrap()
        );
    }

    /// A leaf whose refund timelock is not expiring comes back as it went in,
    /// without a call to the operators.
    #[async_test_all]
    async fn a_leaf_not_due_comes_back_as_it_went_in() {
        let (manager, signer) = timelock_manager().await;
        let held_under = TreeNodeId::generate();
        let held_key = signer.get_public_key_for_leaf(&held_under).await.unwrap();
        let pedigree = LeafPedigree {
            leaf: create_test_leaf_held_under("leaf", held_key),
            ancestors: Vec::new(),
        };

        let checked = manager
            .check_renew_nodes(vec![RenewalCandidate {
                pedigree: pedigree.clone(),
                signing_key: LeafSigningKey {
                    derived_from: held_under,
                },
            }])
            .await
            .unwrap();

        assert_eq!(checked.len(), 1);
        assert_eq!(checked[0].leaf, pedigree.leaf);
        assert_eq!(checked[0].ancestors, pedigree.ancestors);
    }

    const SPARK_SEQUENCE_FLAG: u32 = 1 << 30;

    /// A returned leaf with a refund at `refund_timelock` and, as most leaves
    /// have, a direct tx with both direct refunds.
    #[expect(clippy::decimal_bitwise_operands)]
    fn returned_leaf(user_key: bitcoin::secp256k1::PublicKey, refund_timelock: u32) -> TreeNode {
        let mut leaf = create_test_leaf_held_under("leaf", user_key);
        leaf.status = TreeNodeStatus::Returned;
        leaf.node_tx.input[0].sequence = Sequence::from_consensus(1_000 | SPARK_SEQUENCE_FLAG);
        let mut direct_tx = leaf.node_tx.clone();
        direct_tx.input[0].sequence = Sequence::from_consensus(1_050 | SPARK_SEQUENCE_FLAG);
        leaf.direct_tx = Some(direct_tx);
        let refund_tx = leaf.refund_tx.as_mut().unwrap();
        refund_tx.input[0].sequence =
            Sequence::from_consensus(refund_timelock | SPARK_SEQUENCE_FLAG);
        leaf.direct_refund_tx = leaf.refund_tx.clone();
        leaf.direct_from_cpfp_refund_tx = leaf.refund_tx.clone();
        leaf
    }

    /// A returned leaf above the operators' threshold takes the decrement; at or
    /// below it, the same arm an expiring available leaf would.
    #[async_test_all]
    async fn a_returned_leaf_takes_the_decrement_only_above_the_threshold() {
        let (_, signer) = timelock_manager().await;
        let key = signer
            .get_public_key_for_leaf(&"leaf".parse().unwrap())
            .await
            .unwrap();
        let with_node_timelock = |refund_timelock, node_timelock: u32| {
            let mut leaf = returned_leaf(key, refund_timelock);
            leaf.node_tx.input[0].sequence =
                Sequence::from_consensus(node_timelock | SPARK_SEQUENCE_FLAG);
            leaf
        };

        assert_eq!(
            RenewalArm::for_leaf(&with_node_timelock(500, 1_000)),
            RenewalArm::DecrementRefund
        );
        assert_eq!(
            RenewalArm::for_leaf(&with_node_timelock(300, 1_000)),
            RenewalArm::Refund
        );
        assert_eq!(
            RenewalArm::for_leaf(&with_node_timelock(300, 100)),
            RenewalArm::Node
        );
        assert_eq!(
            RenewalArm::for_leaf(&with_node_timelock(200, 0)),
            RenewalArm::ZeroTimelock
        );
        assert!(!RenewalArm::DecrementRefund.builds_on_parent());
    }

    fn spent_outpoint(tx: &Transaction) -> OutPoint {
        tx.input[0].previous_output
    }

    fn timelock(tx: &Transaction) -> u32 {
        tx.input[0].sequence.to_consensus_u32()
    }

    /// The refunds land one interval lower, where the operators expect them,
    /// each spending the node tx it spent before.
    #[async_test_all]
    #[expect(clippy::decimal_bitwise_operands)]
    async fn a_decrement_re_signs_every_refund_one_interval_lower() {
        let (_, signer) = timelock_manager().await;
        let key = signer
            .get_public_key_for_leaf(&"leaf".parse().unwrap())
            .await
            .unwrap();
        let leaf = returned_leaf(key, 500);
        let node_outpoint = OutPoint {
            txid: leaf.node_tx.compute_txid(),
            vout: 0,
        };
        let direct_outpoint = OutPoint {
            txid: leaf.direct_tx.as_ref().unwrap().compute_txid(),
            vout: 0,
        };

        let jobs = decrement_refund_signing_jobs(&leaf, key, Network::Regtest).unwrap();

        let job = |job_type| {
            jobs.iter()
                .find(|j| j.job_type == job_type)
                .unwrap_or_else(|| panic!("no {job_type:?} job"))
        };
        assert_eq!(jobs.len(), 3);
        let cpfp = job(SigningJobType::CpfpRefund);
        assert_eq!(timelock(&cpfp.tx), 400 | SPARK_SEQUENCE_FLAG);
        assert_eq!(spent_outpoint(&cpfp.tx), node_outpoint);
        assert!(cpfp.tx.output.iter().any(is_ephemeral_anchor_output));
        let direct = job(SigningJobType::DirectRefund);
        assert_eq!(timelock(&direct.tx), 450 | SPARK_SEQUENCE_FLAG);
        assert_eq!(spent_outpoint(&direct.tx), direct_outpoint);
        let direct_from_cpfp = job(SigningJobType::DirectFromCpfpRefund);
        assert_eq!(timelock(&direct_from_cpfp.tx), 450 | SPARK_SEQUENCE_FLAG);
        assert_eq!(spent_outpoint(&direct_from_cpfp.tx), node_outpoint);
        // The refunds pay the key the leaf is held under.
        let script = bitcoin::ScriptBuf::new_p2tr(
            &bitcoin::secp256k1::Secp256k1::new(),
            key.x_only_public_key().0,
            None,
        );
        for job in &jobs {
            assert_eq!(job.tx.output[0].script_pubkey, script);
        }
    }

    /// An unaligned refund lands on the interval boundary at or below one
    /// interval lower, as the operators compute it.
    #[async_test_all]
    #[expect(clippy::decimal_bitwise_operands)]
    async fn a_decrement_of_an_unaligned_refund_rounds_down() {
        let (_, signer) = timelock_manager().await;
        let key = signer
            .get_public_key_for_leaf(&"leaf".parse().unwrap())
            .await
            .unwrap();

        let jobs =
            decrement_refund_signing_jobs(&returned_leaf(key, 550), key, Network::Regtest).unwrap();

        assert_eq!(timelock(&jobs[0].tx), 400 | SPARK_SEQUENCE_FLAG);
    }

    /// The operators require exactly the refunds the leaf already has.
    #[async_test_all]
    async fn a_decrement_replaces_only_the_refunds_the_leaf_has() {
        let (_, signer) = timelock_manager().await;
        let key = signer
            .get_public_key_for_leaf(&"leaf".parse().unwrap())
            .await
            .unwrap();
        let mut leaf = returned_leaf(key, 500);
        leaf.direct_refund_tx = None;
        leaf.direct_from_cpfp_refund_tx = None;

        let jobs = decrement_refund_signing_jobs(&leaf, key, Network::Regtest).unwrap();

        assert_eq!(
            jobs.iter().map(|j| j.job_type).collect::<Vec<_>>(),
            [SigningJobType::CpfpRefund]
        );

        let mut leaf = returned_leaf(key, 500);
        leaf.direct_tx = None;
        assert!(decrement_refund_signing_jobs(&leaf, key, Network::Regtest).is_err());
    }
}
