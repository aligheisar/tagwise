use std::{
    rc::Rc,
    sync::mpsc::{Receiver, TryRecvError},
};

use anyhow::{Result, anyhow};
use gpui_kit::component::{
    Disableable,
    bubble::{Bubble, BubbleVariant},
    button::{Button, ButtonVariants},
    input::{Input, InputState},
    message::{Message, MessageAlignment, MessageContent, MessageHeader},
    message_scroller::{MessageScroller, MessageScrollerState},
    toolbar::Toolbar,
};
use gpui_kit::{Context, Div, Entity, Window, prelude::*, px};
use tagwise_app::{AssistantEvent, Cancel, Question, Turn};

use crate::{desktop::Desktop, style::*};

pub(crate) struct AssistantView {
    input: Entity<InputState>,
    conversation: Rc<[Turn]>,
    transcript: Entity<MessageScrollerState>,
    conversation_batch: Option<String>,
    active: Option<(Cancel, Receiver<AssistantEvent>)>,
    activity: String,
    pub(super) attention: Vec<(String, String)>,
    pub(super) visible: bool,
}

impl AssistantView {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Ask about this batch"));
        cx.subscribe_in(&input, window, |desktop, input, event, window, cx| {
            if matches!(
                event,
                gpui_kit::component::input::InputEvent::PressEnter { .. }
            ) {
                let instruction = input.read(cx).value().to_string();
                let result = desktop.submit_assistant(instruction, window, cx);
                desktop.changed(result, cx);
            }
        })
        .detach();
        Self {
            input,
            conversation: Rc::from([]),
            transcript: cx.new(|cx| MessageScrollerState::new(0, cx)),
            conversation_batch: None,
            active: None,
            activity: String::new(),
            attention: Vec::new(),
            visible: false,
        }
    }

    pub(crate) fn running(&self) -> bool {
        self.active.is_some()
    }
}

impl Desktop {
    pub(super) fn toggle_assistant(&mut self, cx: &mut Context<Self>) {
        self.assistant.visible = !self.assistant.visible;
        let result = if self.assistant.visible {
            self.refresh_conversation(cx)
        } else {
            Ok(())
        };
        self.changed(result, cx);
    }

    pub(super) fn refresh_conversation(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let (batch, conversation) = if let Some(review) = &self.review.current {
            (
                Some(review.batch.id.clone()),
                self.app
                    .conversation(&review.batch.id, review.version.turn, 100)?,
            )
        } else {
            (None, Vec::new())
        };
        let assistant = &mut self.assistant;
        let old = assistant.conversation.len();
        let same_batch = assistant.conversation_batch == batch;
        let append = same_batch
            && conversation.len() >= old
            && assistant
                .conversation
                .iter()
                .zip(&conversation)
                .all(|(before, after)| before.id == after.id);
        let new = conversation.len();
        assistant.conversation = conversation.into();
        assistant.conversation_batch = batch;
        assistant.transcript.update(cx, |state, cx| {
            if append {
                if new > old {
                    state.append((new - old) * 2, cx);
                }
            } else {
                state.reset(new * 2, cx);
            }
        });
        Ok(())
    }

    pub(crate) fn poll_assistant(&mut self, cx: &mut Context<Self>) {
        while let Some((_, receive)) = &self.assistant.active {
            match receive.try_recv() {
                Ok(AssistantEvent::Text(text)) => self.assistant.activity = text,
                Ok(AssistantEvent::Tool(tool)) => {
                    self.assistant.activity = format!("{} · {}", tool.label, tool.detail);
                }
                Ok(AssistantEvent::Done(result)) => {
                    self.assistant.active = None;
                    self.assistant.activity.clear();
                    let result = result.and_then(|outcome| {
                        self.notice = format!("Assistant finished · {} changes", outcome.changes);
                        self.refresh_reviews(None, cx)?;
                        self.assistant.attention = outcome.attention;
                        if let Some(id) = outcome
                            .focus
                            .or_else(|| self.assistant.attention.first().map(|item| item.0.clone()))
                        {
                            self.focus_proposal(&id, cx);
                        }
                        Ok(())
                    });
                    self.changed(result, cx);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.assistant.active = None;
                    self.changed(Err(anyhow!("Assistant stopped unexpectedly")), cx);
                }
            }
        }
    }

    fn focus_proposal(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self
            .review
            .current
            .as_ref()
            .and_then(|review| review.batch.operations.iter().position(|op| op.id == id))
        {
            self.review.selected = Some(index);
            if !self.review.visible.contains(&index) {
                self.review.effects = None;
                self.update_proposal_grid(cx);
            }
            if let Some(row) = self.review.visible.iter().position(|&row| row == index) {
                self.proposals.reveal(row, cx);
                if !self.review.table_view {
                    self.review_tree.reveal(format!("proposal:{id}").into(), cx);
                }
            }
        }
    }

    fn submit_assistant(
        &mut self,
        instruction: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let instruction = instruction.trim().to_owned();
        if self.busy() || instruction.is_empty() {
            return Ok(());
        }
        if let Some(question) = self
            .assistant
            .conversation
            .last()
            .and_then(|turn| Question::from_outcome(&turn.outcome))
            && !question.allow_other
            && !question.choices.is_empty()
            && !question.choices.contains(&instruction)
        {
            return Err(anyhow!("Choose one of the assistant’s answers"));
        }
        let review = self
            .review
            .current
            .as_ref()
            .ok_or_else(|| anyhow!("Open a proposal batch first"))?;
        let focus = self
            .review
            .selected
            .and_then(|index| review.batch.operations.get(index))
            .map(|op| op.id.clone());
        self.assistant.active = Some(self.app.start_assistant_turn(
            review.batch.id.clone(),
            review.version,
            instruction,
            focus,
        )?);
        self.assistant.activity = "Waiting for the assistant…".into();
        self.assistant
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.watch(cx);
        Ok(())
    }

    pub(super) fn assistant_panel(&self, cx: &mut Context<Self>) -> Div {
        let assistant = &self.assistant;
        let question = assistant
            .conversation
            .last()
            .and_then(|turn| Question::from_outcome(&turn.outcome));
        let free_text = question
            .as_ref()
            .is_none_or(|q| q.allow_other || q.choices.is_empty());
        card(cx)
            .flex_1()
            .child(
                table_row(cx)
                    .justify_between()
                    .child(panel_title("Review assistant"))
                    .child(
                        Button::new("assistant-clear")
                            .ghost()
                            .label("Clear")
                            .disabled(self.busy() || assistant.conversation.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(
                                    window,
                                    cx,
                                    "Clear this conversation?",
                                    "The review and its revisions will remain available.",
                                    "Clear conversation",
                                    |this, cx| {
                                        if let Some(review) = &mut this.review.current {
                                            review.version = this.app.clear_conversation(
                                                &review.batch.id,
                                                review.version,
                                            )?;
                                        }
                                        this.refresh_conversation(cx)
                                    },
                                );
                            })),
                    ),
            )
            .child(if assistant.conversation.is_empty() {
                empty(
                    "Ask the assistant",
                    "Inspect proposals or request review decisions.",
                )
                .into_any_element()
            } else {
                let conversation = assistant.conversation.clone();
                MessageScroller::new(
                    "assistant-transcript",
                    assistant.transcript.clone(),
                    move |index, _, _| {
                        let Some(turn) = conversation.get(index / 2) else {
                            return gpui_kit::div().into_any_element();
                        };
                        let user = index % 2 == 0;
                        let alignment = if user {
                            MessageAlignment::End
                        } else {
                            MessageAlignment::Start
                        };
                        Message::new()
                            .id((if user { "instruction" } else { "reply" }, turn.id as u64))
                            .alignment(alignment)
                            .header(MessageHeader::new().child(if user {
                                "You"
                            } else {
                                "Assistant"
                            }))
                            .content(
                                MessageContent::new().bubble(
                                    Bubble::new()
                                        .alignment(alignment)
                                        .with_variant(if user {
                                            BubbleVariant::Secondary
                                        } else {
                                            BubbleVariant::Ghost
                                        })
                                        .child(if user {
                                            turn.instruction.clone()
                                        } else {
                                            turn.reply.clone()
                                        }),
                                ),
                            )
                            .into_any_element()
                    },
                )
                .flex_1()
                .min_h_0()
                .into_any_element()
            })
            .when(!assistant.attention.is_empty(), |view| {
                view.child(
                    scroll("assistant-attention")
                        .flex_none()
                        .max_h(px(110.))
                        .p_2()
                        .gap_1()
                        .children(assistant.attention.iter().map(|(id, reason)| {
                            let id = id.clone();
                            Button::new(id.clone())
                                .outline()
                                .label(reason.clone())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.focus_proposal(&id, cx);
                                    cx.notify();
                                }))
                        })),
                )
            })
            .when(!assistant.activity.is_empty(), |view| {
                view.child(
                    Toolbar::new("assistant-activity").content(label(assistant.activity.clone())),
                )
            })
            .when_some(question, |view, question| {
                view.child(row().px_3().flex_wrap().gap_1().children(
                    question.choices.into_iter().map(|choice| {
                        Button::new(choice.clone())
                            .outline()
                            .label(choice.clone())
                            .disabled(self.busy())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let result = this.submit_assistant(choice.clone(), window, cx);
                                this.changed(result, cx);
                            }))
                    }),
                ))
            })
            .child(
                row()
                    .p_3()
                    .gap_2()
                    .when(free_text, |row| {
                        row.child(
                            Input::new(&assistant.input)
                                .aria_label("Ask about this batch")
                                .flex_1(),
                        )
                    })
                    .child(if let Some((cancel, _)) = &assistant.active {
                        let cancel = cancel.clone();
                        Button::new("cancel-assistant")
                            .outline()
                            .label("Cancel")
                            .on_click(move |_, _, _| cancel.cancel())
                    } else {
                        Button::new("send-assistant")
                            .primary()
                            .label("Send")
                            .disabled(self.busy() || !free_text)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let instruction = this.assistant.input.read(cx).value().to_string();
                                let result = this.submit_assistant(instruction, window, cx);
                                this.changed(result, cx);
                            }))
                    }),
            )
    }
}
