//! What the tests of several files are built with.

use crate::*;

pub(crate) fn row(path: &str) -> Row {
    let p = PathBuf::from(path);
    Row {
        name: p.file_name().unwrap().to_string_lossy().into_owned(),
        folder: p.parent().unwrap().to_path_buf(),
        path: p,
        is_dir: false,
        size: 0,
        folder_total: false,
        modified: 0,
        ext: String::new(),
        created: None,
        accessed: None,
        owner: None,
        flags: None,
    }
}

pub(crate) fn rows(n: usize) -> Vec<Row> {
    (0..n).map(|i| row(&format!("/r/{i}"))).collect()
}

/// A window with no saved filters and no history, so an empty query shows results.
pub(crate) fn app() -> App {
    let mut app = App::blank(Engine::new(Vec::new()));
    app.first.saved.clear();
    app
}

/// Every message `task` makes, each one given to `app`, and so on until there are none.
/// Those for the shell come back instead.
pub(crate) fn run(app: &mut App, task: Task<Message>) -> Vec<ForShell> {
    use iced::futures::StreamExt;
    let rt = runtime();
    let mut tasks = vec![task];
    let mut up = Vec::new();
    while let Some(task) = tasks.pop() {
        let Some(mut s) = iced_winit::runtime::task::into_stream(task) else {
            continue;
        };
        while let Some(a) = rt.block_on(s.next()) {
            match a {
                iced_winit::runtime::Action::Output(Message::Shell(m)) => up.push(m),
                iced_winit::runtime::Action::Output(m) => tasks.push(app.update(m)),
                _ => {}
            }
        }
    }
    up
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

/// The messages `task` makes, given to nobody.
pub(crate) fn messages(task: Task<Message>) -> Vec<Message> {
    use iced::futures::StreamExt;
    let actions = iced_winit::runtime::task::into_stream(task).unwrap();
    let actions = runtime().block_on(actions.collect::<Vec<_>>());
    let messages = actions.into_iter().filter_map(|a| match a {
        iced_winit::runtime::Action::Output(m) => Some(m),
        _ => None,
    });
    messages.collect()
}

/// The pick an app that takes `types` asks for.
pub(crate) fn pick(id: i32, types: &[&str]) -> system::Ask {
    system::Ask::Pick(system::Pick {
        id,
        app: Some("Mail".into()),
        types: types.iter().map(|t| t.to_string()).collect(),
    })
}

/// A window over a folder holding `names`, searching in US English and Hebrew.
pub(crate) fn two_layouts(names: &[&str]) -> (App, testkit::TempDir) {
    let dir = testkit::TempDir::new();
    for n in names {
        let file = dir.join(n);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "x").unwrap();
    }
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_once();
    let mut app = App::blank(engine);
    app.keyboards.layouts = vec![
        engine::layout::tables::us(),
        engine::layout::tables::hebrew(),
    ];
    app.keyboards.two_layouts = true;
    app.set_pairs();
    (app, dir)
}

/// Answer the runs the window started, as the workers would, until it asks for no more.
pub(crate) fn settle(app: &mut App) {
    for _ in 0..4 {
        let seq = app.seq;
        let counts = app.run.handle.as_ref().unwrap().type_counts();
        let _ = app.update(Message::Counts { seq, counts });
        let Some(o) = app.readings.other.clone() else {
            return;
        };
        let side = if app.readings.swapped {
            app.line.query().unwrap()
        } else {
            o.reading.query.clone()
        };
        let h = app.engine.search_query(side, app.order.sort());
        let items = h
            .rows(0, OTHER_ROWS)
            .into_iter()
            .map(|r| Item::new(r, &[]))
            .collect();
        let _ = app.update(Message::Side {
            seq,
            items,
            count: h.count(),
        });
        if app.seq == seq {
            return;
        }
    }
    panic!("the reading kept changing");
}

pub(crate) fn words(app: &App) -> Vec<&str> {
    app.line.filters.iter().map(|f| f.word.as_str()).collect()
}

pub(crate) fn items(rows: Vec<Row>) -> Vec<Item> {
    rows.into_iter().map(|r| Item::new(r, &[])).collect()
}

/// Rows from `offset`; `more` when the run goes on after them.
pub(crate) fn page(app: &App, offset: usize, rows: Vec<Row>, more: bool) -> Message {
    let asked = rows.len() + usize::from(!more);
    Message::Rows {
        seq: app.seq,
        offset,
        items: items(rows),
        asked,
        more: false,
    }
}

/// Top hits for the current run, by path.
pub(crate) fn top_hits(app: &App, paths: &[&str]) -> Message {
    Message::TopHits {
        seq: app.seq,
        hits: paths
            .iter()
            .map(|p| TopItem {
                item: Item::new(row(p), &[]),
                why: engine::Why::default(),
                of: Top::Hit,
            })
            .collect(),
    }
}

pub(crate) fn saved(name: &str, query: &str, folder: Option<&str>) -> store::Saved {
    store::Saved {
        name: name.into(),
        query: query.into(),
        folder: folder.map(PathBuf::from),
    }
}
