use super::{Page, PageSettings};
use crate::pipe::Pipe;
use farsite_net::RouteInterceptor;
use farsite_proto::DialogAction;
use std::sync::Arc;

pub(super) fn test_page(routes: RouteInterceptor) -> Arc<Page> {
    let (pipe, _) = Pipe::connect(std::io::empty(), std::io::sink());
    Arc::new(Page::new(
        "page".into(),
        "context".into(),
        pipe,
        PageSettings {
            viewport: (800, 600),
            bootstrap: String::new(),
            policy: Default::default(),
            routes,
            headers: vec![],
            auth_origin: None,
            upstream: reqwest::Client::builder().no_proxy().build().unwrap(),
            dialog: (DialogAction::Accept, None),
            emulation: Default::default(),
        },
    ))
}
