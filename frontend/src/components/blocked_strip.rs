//! BlockedStrip component - says that a card in error holds back the graph.
//!
//! The rule is `follow::blocks_graph`: while a card that is not followed is in
//! error, no view is rebuilt. The card shows its error, but it can be scrolled
//! out of sight, and the views look as they did or are not drawn at all. The
//! strip stands above them and names the card.

use leptos::prelude::*;

use crate::contract_set::ContractSet;
use crate::follow::blocking_cards;

/// How many cards to name before counting the rest.
const SHOWN: usize = 5;

/// Which cards hold the graph back, by filename.
fn blocked_heading(cards: &[String]) -> String {
    if let [card] = cards {
        return format!("A card in error holds back the graph: {}", card);
    }
    let shown = cards[..cards.len().min(SHOWN)].join(", ");
    let rest = match cards.len().saturating_sub(SHOWN) {
        0 => String::new(),
        n => format!(" and {} more", n),
    };
    format!(
        "{} cards in error hold back the graph: {}{}",
        cards.len(),
        shown,
        rest
    )
}

/// What being held back means for the views.
fn blocked_sentence(cards: &[String]) -> &'static str {
    if cards.len() == 1 {
        "The views below do not show the contracts as they are now until it is \
         fixed or deleted."
    } else {
        "The views below do not show the contracts as they are now until they \
         are fixed or deleted."
    }
}

/// Strip above the views while any card holds back the graph; nothing
/// otherwise.
#[component]
pub fn BlockedStrip(contracts: ReadSignal<ContractSet>) -> impl IntoView {
    let cards = Memo::new(move |_| contracts.with(|c| blocking_cards(c.cards())));

    view! {
        <Show when=move || cards.with(|c| !c.is_empty())>
            <div class="alert alert-danger py-2 px-2 mb-2" role="alert" style="font-size: 0.85em;">
                <div style="font-weight: bold;">{move || cards.with(|c| blocked_heading(c))}</div>
                <div>{move || cards.with(|c| blocked_sentence(c))}</div>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("c{}.yaml", i)).collect()
    }

    #[test]
    fn the_strip_names_the_cards_and_counts_past_five() {
        assert_eq!(
            blocked_heading(&named(1)),
            "A card in error holds back the graph: c1.yaml"
        );
        assert_eq!(
            blocked_heading(&named(2)),
            "2 cards in error hold back the graph: c1.yaml, c2.yaml"
        );
        assert_eq!(
            blocked_heading(&named(5)),
            "5 cards in error hold back the graph: c1.yaml, c2.yaml, c3.yaml, c4.yaml, c5.yaml"
        );
        assert_eq!(
            blocked_heading(&named(7)),
            "7 cards in error hold back the graph: c1.yaml, c2.yaml, c3.yaml, c4.yaml, c5.yaml \
             and 2 more"
        );
    }

    #[test]
    fn the_sentence_agrees_with_how_many_there_are() {
        assert!(blocked_sentence(&named(1)).ends_with("until it is fixed or deleted."));
        assert!(blocked_sentence(&named(2)).ends_with("until they are fixed or deleted."));
    }
}
