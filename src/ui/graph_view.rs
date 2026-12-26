use std::collections::BTreeMap;

use tern_sdk::{
    Event, Font, Input, Options, Session, SurfaceOptions,
    ui::{self, Node, SplitDir, View},
    wire::feature,
};

use crate::store::{Chain, Proposition, Store};
use crate::ui::editor_buf::TextBuffer;

const FILTER_ID: &str = "main.graph-filter";

#[derive(Clone, Debug)]
pub enum GraphMsg {
    SelectProp(String),
    FocusFilter,
    ClearFilter,
    Refresh,
    Quit,
}

pub struct GraphApp {
    pub propositions: Vec<Proposition>,
    pub chains: Vec<Chain>,
    pub cluster_count: usize,
    pub filter: TextBuffer,
    pub selected_id: Option<String>,
    pub focus_filter: bool,
}

impl GraphApp {
    pub fn from_store(store: &Store) -> Result<Self, crate::store::StoreError> {
        let view = store.derive_graph_view()?;
        let chains = store.list_chains()?;
        let selected_id = view.propositions.first().map(|p| p.id.clone());
        Ok(Self {
            propositions: view.propositions,
            chains,
            cluster_count: view.clusters.len(),
            filter: TextBuffer::default(),
            selected_id,
            focus_filter: false,
        })
    }

    pub fn filtered_propositions(&self) -> Vec<&Proposition> {
        let q = self.filter.text.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.propositions.iter().collect();
        }
        self.propositions
            .iter()
            .filter(|p| {
                p.name.to_ascii_lowercase().contains(&q)
                    || p.statement.to_ascii_lowercase().contains(&q)
                    || p.aliases.iter().any(|a| a.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn select(&mut self, id: String) {
        if self.propositions.iter().any(|p| p.id == id) {
            self.selected_id = Some(id);
        }
    }

    pub fn step_selection(&mut self, delta: isize) {
        let filtered = self.filtered_propositions();
        if filtered.is_empty() {
            return;
        }
        let current_idx = self
            .selected_id
            .as_deref()
            .and_then(|id| filtered.iter().position(|p| p.id == id))
            .unwrap_or(0) as isize;
        let next = (current_idx + delta).clamp(0, (filtered.len() - 1) as isize) as usize;
        self.selected_id = Some(filtered[next].id.clone());
    }

    pub fn view(&self) -> View<GraphMsg> {
        let by_id: BTreeMap<&str, &Proposition> = self
            .propositions
            .iter()
            .map(|p| (p.id.as_str(), p))
            .collect();
        let filtered = self.filtered_propositions();

        let head = ui::row()
            .key("head")
            .justify("between")
            .child(ui::text("Oku · Knowledge Graph"))
            .child(
                ui::row()
                    .key("stats")
                    .child(ui::badge(format!("{} önerme", self.propositions.len())))
                    .child(ui::badge(format!("{} zincir", self.chains.len())))
                    .child(ui::badge(format!("{} küme", self.cluster_count)))
                    .child(
                        ui::button("Yenile")
                            .key("refresh")
                            .variant("quiet")
                            .on_click(GraphMsg::Refresh),
                    ),
            );

        let filter_row = ui::input()
            .key("graph-filter")
            .text(self.filter.text.clone())
            .cursor(self.filter.utf16_cursor())
            .placeholder("Önerme ara (/ ile odaklan)")
            .icon("search")
            .clear(!self.filter.text.is_empty())
            .on_focus(GraphMsg::FocusFilter)
            .on_action("clear", GraphMsg::ClearFilter);

        let body: Node<GraphMsg> = if filtered.is_empty() {
            ui::card()
                .key("empty")
                .head("Henüz önerme yok")
                .child(ui::md(
                    "Bir öğrenme oturumu (`oku learn`) başlatın veya mevcut bir LearnHarness grafiğini içe aktarın: `oku import learnharness <dizin>`.",
                ))
                .into()
        } else {
            let list_items = filtered.iter().map(|p| {
                let birth = p
                    .provenance
                    .first()
                    .map(|pv| pv.source_id.as_str())
                    .unwrap_or("—");
                ui::item(p.name.clone())
                    .key(p.id.clone())
                    .detail(birth.to_owned())
            });
            let list = ui::list()
                .key("prop-list")
                .children(list_items)
                .on_select(|id| GraphMsg::SelectProp(id.to_owned()));

            let detail = match self.selected_id.as_deref().and_then(|id| by_id.get(id).copied()) {
                Some(prop) => self.render_detail_card(prop, &by_id),
                None => ui::card()
                    .key("detail-none")
                    .head("Önerme seçin")
                    .child(ui::text("Soldaki listeden bir önerme seçin."))
                    .into(),
            };

            ui::split()
                .key("split")
                .dir(SplitDir::Row)
                .sizes(vec![0.42, 0.58])
                .child(list)
                .child(detail)
                .into()
        };

        View::new().main(
            ui::col()
                .key("root")
                .child(head)
                .child(filter_row)
                .child(body),
        )
    }

    fn render_detail_card(
        &self,
        prop: &Proposition,
        by_id: &BTreeMap<&str, &Proposition>,
    ) -> Node<GraphMsg> {
        let mut incoming: Vec<String> = Vec::new();
        let mut outgoing: Vec<String> = Vec::new();
        for ch in &self.chains {
            if ch.conclusion_id == prop.id {
                for p in &ch.premises {
                    if !incoming.contains(p) {
                        incoming.push(p.clone());
                    }
                }
            }
            if ch.premises.contains(&prop.id) && !outgoing.contains(&ch.conclusion_id) {
                outgoing.push(ch.conclusion_id.clone());
            }
        }

        let mut card = ui::card()
            .key(format!("detail-{}", prop.id))
            .head(prop.name.clone())
            .meta(prop.id.clone())
            .child(ui::md(prop.statement.clone()));

        if !prop.aliases.is_empty() {
            card = card.child(ui::text(format!("Eş anlamlılar: {}", prop.aliases.join(" · "))));
        }

        if !incoming.is_empty() {
            let mut row = ui::row().key("incoming");
            row = row.child(ui::text("Öncüller:"));
            for id in incoming {
                let label = by_id
                    .get(id.as_str())
                    .map(|p| format!("← {}", p.name))
                    .unwrap_or_else(|| format!("← {id}"));
                let target = id.clone();
                row = row.child(
                    ui::button(label)
                        .key(format!("in-{id}"))
                        .variant("quiet")
                        .size("sm")
                        .on_click(GraphMsg::SelectProp(target)),
                );
            }
            card = card.child(row);
        }

        if !outgoing.is_empty() {
            let mut row = ui::row().key("outgoing");
            row = row.child(ui::text("Sonuçlar:"));
            for id in outgoing {
                let label = by_id
                    .get(id.as_str())
                    .map(|p| format!("→ {}", p.name))
                    .unwrap_or_else(|| format!("→ {id}"));
                let target = id.clone();
                row = row.child(
                    ui::button(label)
                        .key(format!("out-{id}"))
                        .variant("quiet")
                        .size("sm")
                        .on_click(GraphMsg::SelectProp(target)),
                );
            }
            card = card.child(row);
        }

        if !prop.provenance.is_empty() {
            let sources = prop
                .provenance
                .iter()
                .map(|pv| {
                    if pv.message_id.is_empty() {
                        pv.source_id.clone()
                    } else {
                        format!("{}#{}", pv.source_id, pv.message_id)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            card = card.child(ui::text(format!("Kaynaklar: {sources}")));
        }

        card.into()
    }
}

pub fn run_graph_surface(store: &Store) -> Result<(), Box<dyn std::error::Error>> {
    let Some(mut session) = Session::<GraphMsg>::connect(
        Options::new()
            .feature(feature::EDIT)
            .feature(feature::UNDO),
    )?
    else {
        return Err(
            "Oku Knowledge Graph arayüzü Tern Surface Protocol gerektirir; Tern içinde çalıştırın."
                .into(),
        );
    };
    let sf = session.open(
        SurfaceOptions::screen()
            .font(Font::Sans)
            .title("Oku · Knowledge Graph"),
    )?;
    let mut app = GraphApp::from_store(store)?;
    session.render(sf, app.view())?;

    while let Some(input) = session.next(None)? {
        match input {
            Input::Msg(GraphMsg::SelectProp(id), _) => app.select(id),
            Input::Msg(GraphMsg::FocusFilter, _) => {
                app.focus_filter = true;
                session.focus(sf, Some(FILTER_ID))?;
            }
            Input::Msg(GraphMsg::ClearFilter, _) => app.filter.clear(),
            Input::Msg(GraphMsg::Refresh, _) => app = GraphApp::from_store(store)?,
            Input::Msg(GraphMsg::Quit, _) => break,
            Input::Event(Event::Edit(ev)) if app.focus_filter && ev.id == FILTER_ID => {
                app.filter
                    .apply_utf16_edit(ev.from, ev.to, &ev.text, ev.cursor, ev.len);
            }
            Input::Key(key) => {
                if key.is("ctrl+c") || key.is("q") && !app.focus_filter {
                    break;
                }
                if key.is("escape") {
                    if app.focus_filter {
                        app.focus_filter = false;
                        session.focus(sf, None)?;
                    } else {
                        break;
                    }
                } else if app.focus_filter {
                    match key.name.as_str() {
                        "backspace" => app.filter.backspace(),
                        "delete" => app.filter.delete(),
                        "left" => app.filter.move_left(),
                        "right" => app.filter.move_right(),
                        "home" => app.filter.home(),
                        "end" => app.filter.end(),
                        "enter" => {
                            app.focus_filter = false;
                            session.focus(sf, None)?;
                        }
                        _ if !key.ctrl && !key.alt && !key.meta => {
                            if let Some(ref text) = key.text
                                && !text.is_empty()
                            {
                                app.filter.insert(text);
                            }
                        }
                        _ => {}
                    }
                } else {
                    match key.name.as_str() {
                        "/" => {
                            app.focus_filter = true;
                            session.focus(sf, Some(FILTER_ID))?;
                        }
                        "up" | "k" => app.step_selection(-1),
                        "down" | "j" => app.step_selection(1),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        session.render(sf, app.view())?;
    }
    session.close()?;
    Ok(())
}
