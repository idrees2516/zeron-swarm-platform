//! Swarm host bridge: shared state (task list, stats, the open task's live
//! board) plus the `swarm.*` actions the settings page calls. Everything
//! rides the engine's `Swarm*` RPC methods.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Value as Json, json};
use zgx_script::{ScriptHost, Shared, Value};

use crate::auth::text;
use crate::engine::{self, rpc::Watch};
use crate::plugins::json_value;

/// The live board keeps at most this many events for the open task.
const BOARD_EVENTS_MAX: usize = 400;

struct SwarmBridge {
    tasks_shared: RefCell<Vec<Shared>>,
    stats_shared: RefCell<Vec<Shared>>,
    task_shared: RefCell<Vec<Shared>>,
    /// The open task's board (`SwarmGetTask` shape) as plain JSON.
    board: RefCell<Json>,
    open: RefCell<Option<String>>,
    task_watch: RefCell<Option<Watch>>,
    list_watch: RefCell<Option<Watch>>,
    generation: RefCell<u64>,
}

impl SwarmBridge {
    fn new() -> Self {
        Self {
            tasks_shared: RefCell::new(Vec::new()),
            stats_shared: RefCell::new(Vec::new()),
            task_shared: RefCell::new(Vec::new()),
            board: RefCell::new(Json::Null),
            open: RefCell::new(None),
            task_watch: RefCell::new(None),
            list_watch: RefCell::new(None),
            generation: RefCell::new(0),
        }
    }

    fn publish_tasks(&self, tasks: &Json) {
        let value = json_value(tasks);
        for shared in self.tasks_shared.borrow().iter() {
            shared.set(value.clone());
        }
    }

    fn publish_stats(&self, stats: &Json) {
        let value = json_value(stats);
        for shared in self.stats_shared.borrow().iter() {
            shared.set(value.clone());
        }
    }

    fn publish_board(&self) {
        let value = json_value(&self.board.borrow());
        for shared in self.task_shared.borrow().iter() {
            shared.set(value.clone());
        }
    }

    fn set_board(&self, detail: Json) {
        *self.board.borrow_mut() = detail;
        self.publish_board();
    }

    fn append_board_event(&self, event: &Json) {
        let mut board = self.board.borrow_mut();
        let Some(board_object) = board.as_object_mut() else { return };
        let events = board_object
            .entry("events".to_string())
            .or_insert_with(|| Json::Array(Vec::new()));
        if let Some(list) = events.as_array_mut() {
            if list.len() >= BOARD_EVENTS_MAX {
                let drop = list.len() - BOARD_EVENTS_MAX + 1;
                list.drain(0..drop);
            }
            list.push(event.clone());
        }
        drop(board_object);
        drop(board);
        self.publish_board();
    }
}

thread_local! {
    static BRIDGE: Rc<SwarmBridge> = Rc::new(SwarmBridge::new());
}

/// Watch the open task's live board. Replaces any earlier watch (dropping a
/// `Watch` detaches it) and bumps a generation so stale callbacks stop.
fn watch_open_task(rpc: &engine::Rpc, task_id: String, generation: u64) {
    BRIDGE.with(|bridge| {
        *bridge.generation.borrow_mut() = generation;
        let bridge = bridge.clone();
        let watch = rpc.watch(
            "WatchSwarmTask",
            json!({ "taskId": task_id }),
            move |item| {
                bridge.with(|bridge| {
                    if *bridge.generation.borrow() != generation {
                        return;
                    }
                    if item.get("seq").is_some() {
                        // A single event: append it to the open board.
                        bridge.append_board_event(&item);
                    } else {
                        // A full detail snapshot (task, steps, agents,
                        // artifacts, events so far).
                        bridge.set_board(item);
                    }
                });
            },
        );
        *bridge.task_watch.borrow_mut() = Some(watch);
    });
}

fn fetch_stats() {
    let work = async {
        if let Ok(stats) = engine::get().call("SwarmStats", json!({})).await {
            BRIDGE.with(|bridge| bridge.publish_stats(&stats));
        }
    };
    engine::get().spawn(work);
}

pub fn install(host: &ScriptHost) {
    BRIDGE.with(|bridge| {
        bridge
            .tasks_shared
            .borrow_mut()
            .push(host.shared("swarm.tasks", Value::Array(Vec::new())));
        bridge
            .stats_shared
            .borrow_mut()
            .push(host.shared("swarm.stats", Value::Nil));
        bridge
            .task_shared
            .borrow_mut()
            .push(host.shared("swarm.task", Value::Nil));

        if bridge.tasks_shared.borrow().len() == 1 {
            engine::get().on_connect(move |rpc| {
                BRIDGE.with(|bridge| {
                    // Live task list: every frame replaces the whole list.
                    let bridge_for_tasks = bridge.clone();
                    let watch = rpc.watch("WatchSwarmTasks", json!({}), move |item| {
                        bridge_for_tasks.publish_tasks(&item);
                    });
                    *bridge.list_watch.borrow_mut() = Some(watch);
                    fetch_stats();
                    // Re-open the board for whichever task was open before
                    // the (re)connect.
                    let open = bridge.open.borrow().clone();
                    if let Some(task_id) = open {
                        let generation = *bridge.generation.borrow() + 1;
                        watch_open_task(rpc, task_id, generation);
                    }
                });
            });
        }
    });

    host.async_action("swarm.create", move |args| {
        let prompt = args.field("prompt").map(text).unwrap_or_default();
        let mode = args
            .field("mode")
            .map(text)
            .filter(|mode| !mode.is_empty())
            .unwrap_or_else(|| "narrative".into());
        let policy = args
            .field("policy")
            .map(text)
            .filter(|policy| !policy.is_empty())
            .unwrap_or_else(|| "balanced".into());
        async move {
            let reply = engine::get()
                .call(
                    "SwarmCreateTask",
                    json!({ "prompt": prompt, "mode": mode, "policy": policy }),
                )
                .await?;
            fetch_stats();
            Ok(json_value(&reply))
        }
    });

    host.async_action("swarm.cancel", move |args| {
        let task_id = args.field("taskId").map(text).unwrap_or_default();
        async move {
            let reply = engine::get()
                .call("SwarmCancelTask", json!({ "taskId": task_id }))
                .await?;
            Ok(json_value(&reply))
        }
    });

    host.async_action("swarm.pause", move |args| {
        let task_id = args.field("taskId").map(text).unwrap_or_default();
        async move {
            let reply =
                engine::get().call("SwarmPauseTask", json!({ "taskId": task_id })).await?;
            Ok(json_value(&reply))
        }
    });

    host.async_action("swarm.resume", move |args| {
        let task_id = args.field("taskId").map(text).unwrap_or_default();
        async move {
            let reply =
                engine::get().call("SwarmResumeTask", json!({ "taskId": task_id })).await?;
            Ok(json_value(&reply))
        }
    });

    host.async_action("swarm.open", move |args| {
        let task_id = args.field("taskId").map(text).unwrap_or_default();
        async move {
            let detail =
                engine::get().call("SwarmGetTask", json!({ "taskId": task_id })).await?;
            BRIDGE.with(|bridge| {
                *bridge.open.borrow_mut() = Some(task_id.clone());
                bridge.set_board(detail);
                if let Some(rpc) = engine::get().current() {
                    let generation = *bridge.generation.borrow() + 1;
                    watch_open_task(&rpc, task_id, generation);
                }
                Ok(Value::Nil)
            })
        }
    });

    host.async_action("swarm.close", move |_| {
        async move {
            BRIDGE.with(|bridge| {
                *bridge.open.borrow_mut() = None;
                *bridge.task_watch.borrow_mut() = None;
                *bridge.board.borrow_mut() = Json::Null;
                bridge.publish_board();
            });
            Ok(Value::Nil)
        }
    });

    host.async_action("swarm.stats", move |_| {
        async move {
            let stats = engine::get().call("SwarmStats", json!({})).await?;
            BRIDGE.with(|bridge| bridge.publish_stats(&stats));
            Ok(json_value(&stats))
        }
    });

    host.async_action("swarm.web_search", move |args| {
        let query = args.field("query").map(text).unwrap_or_default();
        async move {
            let hits = engine::get()
                .call("SwarmSearchWeb", json!({ "query": query, "limit": 5 }))
                .await?;
            Ok(json_value(&hits))
        }
    });

    host.async_action("swarm.code_search", move |args| {
        let query = args.field("query").map(text).unwrap_or_default();
        let repo = args.field("repo").map(text).filter(|repo| !repo.is_empty());
        async move {
            let hits = engine::get()
                .call(
                    "SwarmSearchCode",
                    json!({ "query": query, "repo": repo, "limit": 10 }),
                )
                .await?;
            Ok(json_value(&hits))
        }
    });

    host.async_action("swarm.memory_search", move |args| {
        let query = args.field("query").map(text).unwrap_or_default();
        async move {
            let hits = engine::get()
                .call("SwarmMemorySearch", json!({ "query": query, "limit": 8 }))
                .await?;
            Ok(json_value(&hits))
        }
    });

    host.async_action("swarm.route_stats", move |_| {
        async move {
            let stats = engine::get().call("SwarmRouteStats", json!({})).await?;
            Ok(json_value(&stats))
        }
    });
}
