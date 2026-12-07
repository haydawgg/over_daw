//! Copy-on-write sharing for large project data.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A value shared between project copies until one of them changes it.
///
/// Cloning is a reference-count bump, so undo snapshots of a project share every
/// track they did not touch. Reading goes through [`Deref`]; any mutable access
/// through [`DerefMut`] first gives this copy its own value (`Arc::make_mut`).
/// It serializes exactly like the inner value.
#[derive(Default)]
pub struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    /// Wraps `value` for sharing.
    #[must_use]
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// Whether both handles point at the same stored value.
    #[must_use]
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        Arc::ptr_eq(&this.0, &other.0)
    }
}

impl<T: Clone> Shared<T> {
    /// Returns the inner value, cloning it only if another copy still shares it.
    #[must_use]
    pub fn into_inner(this: Self) -> T {
        Arc::unwrap_or_clone(this.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        Self::ptr_eq(self, other) || *self.0 == *other.0
    }
}

impl<T: Eq> Eq for Shared<T> {}

impl<T: fmt::Debug> fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Shared<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::Shared;

    #[test]
    fn clones_share_until_one_is_changed() {
        let original = Shared::new(vec![1, 2, 3]);
        let mut copy = original.clone();
        assert!(Shared::ptr_eq(&original, &copy));
        assert_eq!(copy.len(), 3);
        copy.push(4);
        assert!(!Shared::ptr_eq(&original, &copy));
        assert_eq!(*original, vec![1, 2, 3]);
        assert_eq!(*copy, vec![1, 2, 3, 4]);
    }

    #[test]
    fn serializes_like_the_inner_value() {
        let value = Shared::new(vec![7u8, 8]);
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(json, "[7,8]");
        let back: Shared<Vec<u8>> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, value);
    }
}
