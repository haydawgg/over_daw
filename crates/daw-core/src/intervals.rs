//! Immutable interval queries for render snapshots.

#[derive(Debug, Clone)]
pub(crate) struct Intervals<T>(Vec<Interval<T>>);

#[derive(Debug, Clone)]
struct Interval<T> {
    start: u64,
    end: u64,
    max_end: u64,
    value: T,
}

impl<T> Default for Intervals<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Intervals<T> {
    pub fn new(values: impl IntoIterator<Item = (u64, u64, T)>) -> Self {
        let mut nodes: Vec<_> = values
            .into_iter()
            .map(|(start, end, value)| Interval {
                start,
                end,
                max_end: end,
                value,
            })
            .collect();
        nodes.sort_by_key(|node| node.start);
        Self::set_max_end(&mut nodes);
        Self(nodes)
    }

    pub fn visit(&self, start: u64, end: u64, mut visitor: impl FnMut(&T)) {
        fn visit_nodes<T>(
            nodes: &[Interval<T>],
            start: u64,
            end: u64,
            visitor: &mut impl FnMut(&T),
        ) {
            let (left, right) = nodes.split_at(nodes.len() / 2);
            let Some((middle, right)) = right.split_first() else {
                return;
            };
            if middle.max_end <= start {
                return;
            }
            visit_nodes(left, start, end, visitor);
            if middle.start < end {
                if middle.end > start {
                    visitor(&middle.value);
                }
                visit_nodes(right, start, end, visitor);
            }
        }
        if start < end {
            visit_nodes(&self.0, start, end, &mut visitor);
        }
    }

    fn set_max_end(nodes: &mut [Interval<T>]) -> u64 {
        let (left, right) = nodes.split_at_mut(nodes.len() / 2);
        let Some((middle, right)) = right.split_first_mut() else {
            return 0;
        };
        middle.max_end = middle
            .end
            .max(Self::set_max_end(left))
            .max(Self::set_max_end(right));
        middle.max_end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_keeps_long_overlapping_regions_and_excludes_touching_edges() {
        let index = Intervals::new([(12, 13, 3), (0, 90, 1), (2, 12, 2), (13, 100, 4)]);
        let mut found = Vec::new();
        index.visit(12, 13, |value| found.push(*value));
        assert_eq!(found, [1, 3]);
    }
}
