//! Stable partition within each model's original slots. No comparator reads
//! mutable health or equates unrelated models, and credentials are moved once.

use std::collections::{HashMap, VecDeque};

pub(super) fn stable_by_model<T>(ranked: Vec<(String, bool, T)>) -> Vec<T> {
    let mut slots = Vec::with_capacity(ranked.len());
    let mut groups: HashMap<String, (VecDeque<T>, VecDeque<T>)> = HashMap::new();
    for (model, healthy, item) in ranked {
        slots.push(model.clone());
        let (ready, cooling) = groups.entry(model).or_default();
        if healthy {
            ready.push_back(item);
        } else {
            cooling.push_back(item);
        }
    }
    slots
        .into_iter()
        .map(|model| {
            let (ready, cooling) = groups.get_mut(&model).expect("original model slot");
            ready
                .pop_front()
                .or_else(|| cooling.pop_front())
                .expect("one item per slot")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(models: &[&str], healthy: &[bool]) -> Vec<(String, bool, usize)> {
        assert_eq!(models.len(), healthy.len());
        models
            .iter()
            .zip(healthy)
            .enumerate()
            .map(|(i, (model, healthy))| (model.to_string(), *healthy, i))
            .collect()
    }

    #[test]
    fn interleaved_models_keep_original_slots_and_stable_health_order() {
        let models = ["a", "b", "a", "c", "b", "a", "a"];
        let healthy = [false, true, true, false, false, true, false];
        let ids = stable_by_model(rank(&models, &healthy));
        assert_eq!(ids, vec![2, 1, 5, 3, 4, 0, 6]);
        assert_eq!(ids.iter().map(|&i| models[i]).collect::<Vec<_>>(), models);
    }

    #[test]
    fn empty_and_single_cooling_model_are_preserved() {
        assert!(stable_by_model::<usize>(vec![]).is_empty());
        assert_eq!(stable_by_model(rank(&["a"], &[false])), vec![0]);
    }

    #[test]
    fn identical_health_never_changes_source_order() {
        let models = ["b", "a", "b", "c", "a", "b"];
        for healthy in [true, false] {
            assert_eq!(
                stable_by_model(rank(&models, &[healthy; 6])),
                (0..6).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn healthy_backup_beyond_first_four_reaches_bounded_candidate_window() {
        let models = (0..12)
            .map(|i| if i % 2 == 0 { "a" } else { "b" })
            .collect::<Vec<_>>();
        let healthy = (0..12).map(|i| i % 2 == 1 || i == 10).collect::<Vec<_>>();
        let ids = stable_by_model(rank(&models, &healthy));
        let first = ids
            .into_iter()
            .filter(|&i| models[i] == "a")
            .take(4)
            .collect::<Vec<_>>();
        assert_eq!(first, vec![10, 0, 2, 4]);
    }

    #[test]
    fn exhaustive_health_masks_preserve_slots_and_stability() {
        for count in 0..=8 {
            let models = (0..count)
                .map(|i| ["a", "b", "a", "c"][i % 4])
                .collect::<Vec<_>>();
            for mask in 0..(1usize << count) {
                let healthy = (0..count).map(|i| mask & (1 << i) != 0).collect::<Vec<_>>();
                let ids = stable_by_model(rank(&models, &healthy));
                assert_eq!(ids.iter().map(|&i| models[i]).collect::<Vec<_>>(), models);
                for model in ["a", "b", "c"] {
                    let mut expected = (0..count)
                        .filter(|&i| models[i] == model)
                        .collect::<Vec<_>>();
                    expected.sort_by_key(|&i| (!healthy[i], i));
                    assert_eq!(
                        ids.iter()
                            .copied()
                            .filter(|&i| models[i] == model)
                            .collect::<Vec<_>>(),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn items_move_without_clone_or_extra_drop() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        struct Item(usize, Arc<AtomicUsize>);
        impl Drop for Item {
            fn drop(&mut self) {
                self.1.fetch_add(1, Ordering::SeqCst);
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let ranked = (0..6)
            .map(|i| ("a".into(), i % 2 == 1, Item(i, Arc::clone(&drops))))
            .collect();
        let output = stable_by_model(ranked);
        assert_eq!(
            output.iter().map(|i| i.0).collect::<Vec<_>>(),
            vec![1, 3, 5, 0, 2, 4]
        );
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(output);
        assert_eq!(drops.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn repeated_partition_with_same_health_is_idempotent() {
        let models = ["a", "b", "a", "a", "b"];
        let healthy = [false, false, true, false, true];
        let first = stable_by_model(rank(&models, &healthy));
        let second = stable_by_model(
            first
                .iter()
                .map(|&i| (models[i].into(), healthy[i], i))
                .collect(),
        );
        assert_eq!(first, second);
    }
}
