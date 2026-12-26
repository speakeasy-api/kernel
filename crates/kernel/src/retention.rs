//! Inactive sessions retain their transcript, draft, attached files and list
//! position. Only the second, display-ready copy is subject to this budget.
use super::*;

const INACTIVE_BYTES: usize = if cfg!(mobile) { 16 } else { 64 } * 1024 * 1024;

impl Kernel {
    pub(super) fn trim_inactive(&self, cx: &mut Context<Self>) {
        self.trim_to(INACTIVE_BYTES, cx);
    }

    fn trim_to(&self, budget: usize, cx: &mut Context<Self>) {
        let mut total = 0;
        let mut inactive = Vec::new();
        for (key, session) in &self.sessions {
            if self.active() == Some(key) || self.branches.preview_source() == Some(key) {
                continue;
            }
            let Some(views) = &session.views else {
                continue;
            };
            let (last, bytes) = views.timeline.read(cx).cache_usage();
            if bytes > 0 {
                total += bytes;
                inactive.push((last, bytes, &views.timeline));
            }
        }
        if total <= budget {
            return;
        }
        inactive.sort_unstable_by_key(|entry| entry.0);
        for (_, bytes, timeline) in inactive {
            timeline.update(cx, Timeline::release_cache);
            total -= bytes;
            if total <= budget {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use lifecycle::tests::{add, open};

    #[gpui_kit::test]
    fn budget_is_shared_and_never_evicts_the_active_session(cx: &mut gpui_kit::TestAppContext) {
        let (app, cx) = open(cx);
        app.update_in(cx, |app, w, cx| {
            let mut mounted = Vec::new();
            for id in ["oldest", "recent", "active"] {
                let key = add(app, id, true, w, cx);
                let s = app.sessions.get_mut(&key).unwrap();
                s.state.submit("question".repeat(100), false);
                s.state.finish(Ok("done".into()));
                let views = s.views.as_ref().unwrap();
                mounted.push((key, views.timeline.clone(), views.editor.clone()));
                app.sync(w, cx);
            }
            let [(first, old, editor), (_, recent, _), (_, active, _)] = &mounted[..] else {
                unreachable!()
            };
            let single = old.read(cx).cache_usage().1;
            assert!(single > 0);
            app.trim_to(single, cx);
            assert_eq!(old.read(cx).cache_usage().1, 0);
            assert_eq!(recent.read(cx).cache_usage().1, single);
            app.trim_to(0, cx);
            assert_eq!(recent.read(cx).cache_usage().1, 0);
            assert_eq!(active.read(cx).cache_usage().1, single);
            app.select(first, w, cx);
            assert_eq!(old.read(cx).cache_usage().1, single);
            let session = &app.sessions[first];
            assert_eq!(session.state.turns[0].prompt, "question".repeat(100));
            assert_eq!(session.views.as_ref().unwrap().editor, *editor);
        });
    }
}
