//! Reusable storage for the channel references a synchronous call borrows.

/// Room for a table of channel slices, which each call fills from the channels it is given and
/// lends out for that call alone, so that passing channels as `&[&[S]]` or `&mut [&mut [S]]`
/// allocates nothing once the room holds them.
pub struct ChannelViews<S> {
    channels: Vec<*mut [S]>,
}

// SAFETY: the table holds no borrow between calls. Each call overwrites the entries it lends
// from that call's live slices first, and no entry is read after the call returns, so moving or
// sharing the storage between threads never reaches the channels it pointed to.
unsafe impl<S> Send for ChannelViews<S> {}
// SAFETY: as for `Send`; a shared reference reaches no entry, since every method takes
// `&mut self`.
unsafe impl<S> Sync for ChannelViews<S> {}

impl<S> std::fmt::Debug for ChannelViews<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelViews").finish_non_exhaustive()
    }
}

impl<S> Default for ChannelViews<S> {
    fn default() -> Self {
        Self {
            channels: Vec::new(),
        }
    }
}

impl<S> ChannelViews<S> {
    /// Room for `channels` channels.
    #[must_use]
    pub fn new(channels: usize) -> Self {
        let mut views = Self::default();
        views.reserve(channels);
        views
    }

    /// Makes room for `channels` channels, which allocates when there is less room.
    pub fn reserve(&mut self, channels: usize) {
        self.channels.clear();
        self.channels.reserve(channels);
    }

    /// Calls `call` with the `input` channels as one table of slices. More channels than the room
    /// holds allocate.
    pub fn with_inputs<'a, T>(
        &mut self,
        input: impl IntoIterator<Item = &'a [S]>,
        call: impl FnOnce(&[&[S]]) -> T,
    ) -> T
    where
        S: 'a,
    {
        self.channels.clear();
        self.channels.extend(
            input
                .into_iter()
                .map(|channel| (channel as *const [S]).cast_mut()),
        );
        // SAFETY: references and raw pointers to slices have the same layout. Every entry was
        // just written from a shared slice borrowed for `'a`, which outlives this call. The
        // references exist only for the callback, whose signature lets no borrow escape, and the
        // stored pointers are not read again.
        let views = unsafe {
            std::slice::from_raw_parts(self.channels.as_ptr().cast::<&[S]>(), self.channels.len())
        };
        call(views)
    }

    /// Calls `call` with the `output` channels as one table of mutable slices. More channels than
    /// the room holds allocate.
    pub fn with_outputs<'a, T>(
        &mut self,
        output: impl IntoIterator<Item = &'a mut [S]>,
        call: impl FnOnce(&mut [&mut [S]]) -> T,
    ) -> T
    where
        S: 'a,
    {
        self.channels.clear();
        self.channels
            .extend(output.into_iter().map(|channel| channel as *mut [S]));
        // SAFETY: references and raw pointers to slices have the same layout. Every entry was
        // just written from a unique borrow for `'a`, which outlives this call; the iterator
        // yielded them all as live at once, so they do not overlap. The table is borrowed
        // exclusively, and it and the channel borrows exist only for the callback, whose
        // signature lets no borrow escape. The stored pointers are not read again.
        let views = unsafe {
            std::slice::from_raw_parts_mut(
                self.channels.as_mut_ptr().cast::<&mut [S]>(),
                self.channels.len(),
            )
        };
        call(views)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_lend_the_channels_of_each_call() {
        let mut views = ChannelViews::new(2);
        let mut output = [vec![0.0f32; 3], vec![0.0; 3], vec![0.0; 3]];
        let written = views.with_outputs(output.iter_mut().map(|c| &mut c[..2]), |channels| {
            for (index, channel) in channels.iter_mut().enumerate() {
                channel.fill(index as f32 + 1.0);
            }
            channels.len()
        });
        assert_eq!(written, 3);
        assert_eq!(output[2], [3.0, 3.0, 0.0]);
        let sums = views.with_inputs(output.iter().map(Vec::as_slice), |channels| {
            channels
                .iter()
                .map(|channel| channel.iter().sum::<f32>())
                .collect::<Vec<_>>()
        });
        assert_eq!(sums, [2.0, 4.0, 6.0]);
        assert_eq!(views.with_inputs([], |channels| channels.len()), 0);
    }
}
