//! One read of public control metadata per observed element. A batch is
//! scoped to this traversal only. Never fetch field contents until the
//! caller has checked the role, subrole, permissions and target.
use super::*;

const KEYS: [usize; 10] = [
    A_ROLE,
    A_SUBROLE,
    A_DESC,
    A_TITLE,
    A_PLACEHOLDER,
    A_POS,
    A_SIZE,
    A_ENABLED,
    A_HIDDEN,
    A_CHILDREN,
];

fn names() -> CFArrayRef {
    static LIST: OnceLock<Attrs> = OnceLock::new();
    LIST.get_or_init(|| {
        let keys: Vec<Cf> = KEYS.iter().map(|&i| cfstr(WALK_ATTRS[i])).collect();
        let array = cfarray(&keys.iter().map(|v| v.get()).collect::<Vec<_>>());
        Attrs(keys, array)
    })
    .1
    .get()
}

// The array retains its elements. No raw value or borrowed CF reference
// escapes observation. A rejected batch falls back to the old AX reads.
pub(crate) struct ControlMetadata {
    values: Option<Vals>,
}
impl ControlMetadata {
    pub(crate) fn read(el: &El) -> Self {
        Self { values: batch(el) }
    }
    pub(crate) fn role(&self, el: &El) -> String {
        self.string(A_ROLE).unwrap_or_else(|| el.role())
    }
    fn string(&self, key: usize) -> Option<String> {
        unsafe { to_string(self.values.as_ref()?.raw(key)) }
    }
    pub(crate) fn hidden(&self) -> bool {
        self.values.as_ref().and_then(|v| v.b(A_HIDDEN)) == Some(true)
    }
    pub(crate) fn caption(&self, el: &El) -> Option<String> {
        [A_DESC, A_TITLE, A_PLACEHOLDER]
            .into_iter()
            .find_map(|key| {
                let value = if self.values.is_some() {
                    self.string(key)
                } else {
                    el.str_attr(WALK_ATTRS[key])
                };
                value.filter(|s| !s.trim().is_empty() && s.len() <= 110)
            })
    }
    pub(crate) fn usable(&self, el: &El, role: &str) -> bool {
        if self.hidden() {
            return false;
        }
        let enabled = self
            .values
            .as_ref()
            .and_then(|v| v.b(A_ENABLED))
            .or_else(|| el.bool_attr("AXEnabled"));
        if enabled == Some(false) {
            return false;
        }
        let subrole = self.string(A_SUBROLE).or_else(|| {
            // A missing subrole must never make private text readable.
            if self.values.is_none() || matches!(role, "AXTextField" | "AXTextArea") {
                el.str_attr("AXSubrole")
            } else {
                None
            }
        });
        subrole.as_deref() != Some("AXSecureTextField")
    }
    pub(crate) fn frame(&self, el: &El) -> Option<Rect> {
        self.values
            .as_ref()
            .and_then(Vals::rect)
            .or_else(|| el.frame())
    }
    pub(crate) fn children(&self, el: &El) -> Vec<El> {
        match self.values.as_ref().map(|v| v.children) {
            Some(BatchChildren::Array(arr)) => unsafe {
                let n = CFArrayGetCount(arr);
                (0..n)
                    .filter_map(|i| El::retained(CFArrayGetValueAtIndex(arr, i)))
                    .collect()
            },
            Some(BatchChildren::Unsupported) => Vec::new(),
            _ => el.els_attr("AXChildren"),
        }
    }
    #[cfg(test)]
    pub(crate) fn scalar() -> Self {
        Self { values: None }
    }
}

fn batch(el: &El) -> Option<Vals> {
    let mut raw: CFArrayRef = std::ptr::null();
    let code = unsafe { AXUIElementCopyMultipleAttributeValues(el.0, names(), 0, &mut raw) };
    if raw.is_null() {
        return None;
    }
    let result = Cf(raw);
    if code != kAXErrorSuccess
        || unsafe {
            !is_type(result.get(), cf_array_type_id())
                || CFArrayGetCount(raw) != KEYS.len() as CFIndex
        }
    {
        return None;
    }
    let mut slots = [std::ptr::null(); WALK_ATTR_COUNT];
    for (i, &key) in KEYS.iter().enumerate() {
        let v = unsafe { CFArrayGetValueAtIndex(raw, i as CFIndex) };
        if key == A_CHILDREN
            || !unsafe {
                is_type(v, ax_value_type_id()) && AXValueGetType(v) == kAXValueAXErrorType
            }
        {
            slots[key] = v;
        }
    }
    let children = batch_children(slots[A_CHILDREN]);
    Some(Vals {
        slots,
        children,
        _backing: result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_field_values_or_identity_in_the_metadata_query() {
        assert!(!KEYS.contains(&A_VALUE));
        assert!(!KEYS
            .iter()
            .any(|&id| matches!(WALK_ATTRS[id], "AXIdentifier" | "AXSelectedText")));
        for (i, index) in KEYS.iter().enumerate() {
            assert!(!KEYS[..i].contains(index))
        }
    }
}
