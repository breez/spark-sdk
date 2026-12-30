use bitcoin::{
    Address, Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, absolute::LockTime,
    key::Secp256k1, secp256k1::PublicKey, transaction::Version,
};

use spark::{Network, services::ServiceError};

#[derive(Debug, Clone)]
pub enum TreeBlueprint {
    Leaf {
        value: u64,
    },
    Branch {
        value: u64,
        children: Vec<TreeBlueprint>,
    },
    /// A node whose subtree a later creation call builds.
    Split {
        value: u64,
    },
}

impl TreeBlueprint {
    pub fn value(&self) -> u64 {
        match self {
            TreeBlueprint::Leaf { value }
            | TreeBlueprint::Branch { value, .. }
            | TreeBlueprint::Split { value } => *value,
        }
    }

    #[cfg(test)]
    pub fn depth(&self) -> usize {
        match self {
            TreeBlueprint::Leaf { .. } | TreeBlueprint::Split { .. } => 0,
            TreeBlueprint::Branch { children, .. } => children
                .iter()
                .map(TreeBlueprint::depth)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        }
    }

    #[cfg(test)]
    pub fn max_children(&self) -> usize {
        match self {
            TreeBlueprint::Leaf { .. } | TreeBlueprint::Split { .. } => 0,
            TreeBlueprint::Branch { children, .. } => {
                let own = children.len();
                let child_max = children
                    .iter()
                    .map(TreeBlueprint::max_children)
                    .max()
                    .unwrap_or(0);
                own.max(child_max)
            }
        }
    }

    pub fn leaf_count(&self) -> usize {
        match self {
            TreeBlueprint::Leaf { .. } => 1,
            TreeBlueprint::Split { .. } => 0,
            TreeBlueprint::Branch { children, .. } => {
                children.iter().map(TreeBlueprint::leaf_count).sum()
            }
        }
    }

    pub fn leaf_values(&self) -> Vec<u64> {
        match self {
            TreeBlueprint::Leaf { value } => vec![*value],
            TreeBlueprint::Split { .. } => Vec::new(),
            TreeBlueprint::Branch { children, .. } => children
                .iter()
                .flat_map(TreeBlueprint::leaf_values)
                .collect(),
        }
    }

    pub fn children(&self) -> &[TreeBlueprint] {
        match self {
            TreeBlueprint::Leaf { .. } | TreeBlueprint::Split { .. } => &[],
            TreeBlueprint::Branch { children, .. } => children,
        }
    }

    pub fn is_leaf(&self) -> bool {
        matches!(self, TreeBlueprint::Leaf { .. })
    }
}

pub fn build_tree_blueprint(
    mut leaf_values: Vec<u64>,
    branch_factor: usize,
) -> Result<TreeBlueprint, ServiceError> {
    if leaf_values.is_empty() {
        return Err(ServiceError::Generic(
            "leaf_values must not be empty".to_string(),
        ));
    }

    if branch_factor < 2 {
        return Err(ServiceError::Generic(format!(
            "branch_factor must be at least 2, got {branch_factor}"
        )));
    }

    for &v in &leaf_values {
        if v == 0 || !v.is_power_of_two() {
            return Err(ServiceError::Generic(format!(
                "leaf value {v} is not a power of two"
            )));
        }
    }

    leaf_values.sort_unstable_by(|a, b| b.cmp(a));

    Ok(build_subtree(&leaf_values, branch_factor))
}

fn build_subtree(leaves: &[u64], branch_factor: usize) -> TreeBlueprint {
    if let [value] = leaves {
        return TreeBlueprint::Leaf { value: *value };
    }

    if leaves.len() <= branch_factor {
        let children: Vec<TreeBlueprint> = leaves
            .iter()
            .map(|&v| TreeBlueprint::Leaf { value: v })
            .collect();
        let value = children.iter().map(TreeBlueprint::value).sum();
        return TreeBlueprint::Branch { value, children };
    }

    let chunk_size = leaves.len().div_ceil(branch_factor);
    let children: Vec<TreeBlueprint> = leaves
        .chunks(chunk_size)
        .map(|chunk| build_subtree(chunk, branch_factor))
        .collect();
    let value = children.iter().map(TreeBlueprint::value).sum();

    TreeBlueprint::Branch { value, children }
}

pub fn create_branch_spark_tx(
    previous_output: OutPoint,
    sequence: Sequence,
    children: &[(Amount, ScriptBuf)],
    include_anchor: bool,
) -> Transaction {
    let mut outputs: Vec<TxOut> = children
        .iter()
        .map(|(value, script_pubkey)| TxOut {
            value: *value,
            script_pubkey: script_pubkey.clone(),
        })
        .collect();

    if include_anchor {
        outputs.push(ephemeral_anchor_output());
    }

    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output,
            sequence,
            ..Default::default()
        }],
        output: outputs,
    }
}

fn ephemeral_anchor_output() -> TxOut {
    TxOut {
        // Pay-to-anchor (P2A)
        script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
        value: Amount::from_sat(0),
    }
}

pub fn p2tr_script_pubkey(verifying_key: &PublicKey, network: Network) -> ScriptBuf {
    let secp = Secp256k1::new();
    let addr = Address::p2tr(
        &secp,
        verifying_key.x_only_public_key().0,
        None,
        Into::<bitcoin::Network>::into(network),
    );
    addr.script_pubkey()
}

#[cfg(test)]
mod tests;
