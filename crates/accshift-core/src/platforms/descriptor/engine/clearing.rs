//! What clearing the live state could not remove.

use super::state_item::StateItem;
#[allow(unused_imports)]
use super::*;

impl DescriptorService {
    /// Clears the live session for a fresh sign-in, or says what of it is
    /// still there: the setup would take it for the account being added.
    pub(super) fn clear_for_sign_in(&self, app: &dyn AppContext) -> Result<(), String> {
        self.clear_live_state(app)?;
        let runtime = self.runtime(app)?;
        for item in StateItem::all(&runtime.profile.state).filter(|item| item.clear_on_setup()) {
            match item {
                StateItem::File(file) => remove(&runtime.spec_path(&file.live)?)?,
                StateItem::Dir(dir) => remove(&runtime.spec_path(&dir.live)?)?,
                StateItem::Value(value) => {
                    if reg::read_raw(value.root, &value.key, &value.value).is_some() {
                        let name = reg::display(value.root, &value.key, &value.value);
                        return Err(format!("Could not remove {name}"));
                    }
                }
            }
        }
        Ok(())
    }
}
