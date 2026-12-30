use std::fmt::Debug;
use std::future::Future;

const DEFAULT_PAGING_LIMIT: u64 = 100;
const DEFAULT_PAGING_OFFSET: u64 = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagingFilter {
    pub offset: u64,
    pub limit: u64,
    pub order: Order,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Ascending,
    Descending,
}

impl From<Order> for crate::operator::rpc::spark::Order {
    fn from(value: Order) -> Self {
        match value {
            Order::Ascending => crate::operator::rpc::spark::Order::Ascending,
            Order::Descending => crate::operator::rpc::spark::Order::Descending,
        }
    }
}

impl PagingFilter {
    pub fn new(offset: Option<u64>, limit: Option<u64>, order: Option<Order>) -> Self {
        Self {
            offset: offset.unwrap_or(DEFAULT_PAGING_OFFSET),
            limit: limit.unwrap_or(DEFAULT_PAGING_LIMIT),
            order: order.unwrap_or(Order::Descending),
        }
    }

    /// The offset in the operators' signed wire type.
    pub(crate) fn offset_i64(&self) -> i64 {
        i64::try_from(self.offset).unwrap_or(i64::MAX)
    }

    /// The limit in the operators' signed wire type.
    pub(crate) fn limit_i64(&self) -> i64 {
        i64::try_from(self.limit).unwrap_or(i64::MAX)
    }

    #[must_use]
    pub fn next(&self) -> Self {
        Self {
            offset: self.offset.saturating_add(self.limit),
            limit: self.limit,
            order: self.order,
        }
    }

    pub fn next_from_offset(&self, offset: i64) -> Option<Self> {
        if offset <= 0 {
            return None;
        }

        Some(self.next())
    }
}

impl Default for PagingFilter {
    fn default() -> Self {
        Self {
            offset: DEFAULT_PAGING_OFFSET,
            limit: DEFAULT_PAGING_LIMIT,
            order: Order::Descending,
        }
    }
}

pub struct PagingResult<T> {
    pub items: Vec<T>,
    pub next: Option<PagingFilter>,
}

impl<T> PagingResult<T> {
    pub fn complete(items: Vec<T>) -> Self {
        Self { items, next: None }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn map<U, F>(self, f: F) -> PagingResult<U>
    where
        F: Fn(T) -> U,
    {
        PagingResult {
            items: self.items.into_iter().map(f).collect(),
            next: self.next,
        }
    }
}

impl<T: Debug> Debug for PagingResult<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagingResult")
            .field("items", &self.items)
            .field("next", &self.next)
            .finish()
    }
}

pub async fn pager<T, F, E>(
    query_fn: impl Fn(PagingFilter) -> F,
    mut paging_filter: PagingFilter,
) -> Result<PagingResult<T>, E>
where
    F: Future<Output = Result<PagingResult<T>, E>>,
{
    let mut res = Vec::new();
    loop {
        let offset = paging_filter.offset;
        let resp = query_fn(paging_filter).await?;

        // If no items are returned, break the loop
        if resp.items.is_empty() {
            break;
        }

        res.extend(resp.items);

        // If there is no next page, break the loop
        let Some(next) = resp.next else {
            break;
        };

        // If the next page's offset is less than or equal to the current offset, break the loop
        if next.offset <= offset {
            break;
        }
        paging_filter = next;
    }

    Ok(PagingResult::complete(res))
}
#[cfg(test)]
mod tests;
