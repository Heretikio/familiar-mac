//! Paging through a long container (DESIGN 6.3): `mac_read` `offset` and
//! `limit` page through the children of `ref_id`, and every container cut
//! at 50 children ends with a line naming the exact next call.

use fm_proto::errors::ErrorCode;
use fm_proto::os::TOOL_PREFIX;

use crate::roles::thousands;
use crate::shape::CHILD_CAP;
use crate::{Fail, err};

/// Most children one page shows.
pub(crate) const MAX_LIMIT: usize = 500;

/// One page of a container's children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Page {
    pub offset: usize,
    pub limit: usize,
}

/// The page asked for, or `invalid_args` when `offset` or `limit` come
/// without `ref_id`.
pub(crate) fn page_of(
    offset: Option<u32>,
    limit: Option<u32>,
    ref_id: Option<&str>,
) -> Result<Option<Page>, Fail> {
    if offset.is_none() && limit.is_none() {
        return Ok(None);
    }
    if ref_id.is_none() {
        return Err(err(
            ErrorCode::InvalidArgs,
            "offset and limit page through the children of one element, so they need ref_id: the ref of the table, list or container to page through. Example: {\"ref_id\":\"m40\",\"offset\":50,\"limit\":50}",
        ));
    }
    Ok(Some(Page {
        offset: offset.unwrap_or(0) as usize,
        limit: (limit.map(|l| l as usize).unwrap_or(CHILD_CAP)).clamp(1, MAX_LIMIT),
    }))
}

/// What a container left out: children before and after the shown ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Hidden {
    pub before: usize,
    pub after: usize,
    /// The offset of the first child after the shown ones.
    pub next: usize,
    /// The count after the shown ones is a lower bound (the walk stopped
    /// inside the container).
    pub at_least: bool,
}

impl Hidden {
    pub fn any(&self) -> bool {
        self.before + self.after > 0
    }
}

/// The continuation line of a container: `... 450 more rows: mac_read
/// ref_id=m40 offset=50`. Without a ref the container cannot be paged, so
/// the line points at mac_find.
pub(crate) fn continuation(
    depth: usize,
    h: &Hidden,
    rows: bool,
    role: &str,
    container_ref: Option<&str>,
) -> String {
    let pad = " ".repeat(depth);
    let total = h.before + h.after;
    // Only the count after the shown ones can fall short.
    let least = if h.at_least && h.after > 0 {
        "at least "
    } else {
        ""
    };
    let what = if rows {
        format!(
            "{least}{} more row{}",
            thousands(total),
            if total == 1 { "" } else { "s" }
        )
    } else {
        format!("{least}{} more in this {role}", thousands(total))
    };
    let Some(r) = container_ref else {
        return format!("{pad}... {what} not shown: use {TOOL_PREFIX}find to reach them.");
    };
    match (h.before, h.after) {
        (0, _) => format!(
            "{pad}... {what}: {TOOL_PREFIX}read ref_id={r} offset={}",
            h.next
        ),
        (b, 0) => format!(
            "{pad}... {what} before these: {TOOL_PREFIX}read ref_id={r} offset={}",
            b.saturating_sub(CHILD_CAP)
        ),
        (b, _) => format!(
            "{pad}... {what}: {TOOL_PREFIX}read ref_id={r} offset={} (offset={} for the {} before these)",
            h.next,
            b.saturating_sub(CHILD_CAP),
            thousands(b)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_needs_a_ref() {
        assert_eq!(page_of(None, None, None).unwrap(), None);
        let e = page_of(Some(50), None, None).unwrap_err();
        assert_eq!(e.err.code, ErrorCode::InvalidArgs);
        assert!(e.err.message.contains("Example: {\"ref_id\""), "{e:?}");
        assert_eq!(
            page_of(Some(50), None, Some("m4")).unwrap(),
            Some(Page {
                offset: 50,
                limit: 50
            })
        );
        assert_eq!(
            page_of(None, Some(900), Some("m4")).unwrap().unwrap().limit,
            500
        );
    }

    #[test]
    fn continuation_names_the_next_call() {
        let h = Hidden {
            before: 0,
            after: 450,
            next: 50,
            at_least: false,
        };
        assert_eq!(
            continuation(2, &h, true, "table", Some("m40")),
            "  ... 450 more rows: mac_read ref_id=m40 offset=50"
        );
        assert_eq!(
            continuation(1, &h, false, "list", None),
            " ... 450 more in this list not shown: use mac_find to reach them."
        );
        let h = Hidden {
            before: 100,
            after: 380,
            next: 120,
            at_least: false,
        };
        assert_eq!(
            continuation(1, &h, true, "table", Some("m4")),
            " ... 480 more rows: mac_read ref_id=m4 offset=120 (offset=50 for the 100 before these)"
        );
        let h = Hidden {
            at_least: true,
            ..Hidden::default()
        };
        let h = Hidden {
            after: 312,
            next: 11,
            ..h
        };
        assert_eq!(
            continuation(1, &h, true, "table", Some("m5")),
            " ... at least 312 more rows: mac_read ref_id=m5 offset=11"
        );
        let h = Hidden {
            before: 396,
            after: 0,
            next: 396,
            at_least: true,
        };
        assert_eq!(
            continuation(1, &h, true, "table", Some("m5")),
            " ... 396 more rows before these: mac_read ref_id=m5 offset=346"
        );
    }
}
