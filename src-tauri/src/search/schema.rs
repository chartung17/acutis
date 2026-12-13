use tantivy::schema::{Field, Schema, FAST, INDEXED, STORED, TEXT};

#[derive(Debug, Clone, Copy)]
pub struct SearchFields {
    pub message_id: Field,
    pub account_id: Field,
    pub date: Field,
    pub subject: Field,
    pub from: Field,
    pub to: Field,
    pub body: Field,
}

/// Builds the strictly immutable Tantivy schema.
/// Mutable state (is_read, is_starred, folder_id, is_deleted) lives exclusively in SQLite.
pub fn build_schema() -> (Schema, SearchFields) {
    let mut builder = Schema::builder();

    let message_id = builder.add_u64_field("message_id", STORED | INDEXED | FAST);
    let account_id = builder.add_u64_field("account_id", INDEXED | FAST);
    let date = builder.add_i64_field("date", INDEXED | FAST);
    let subject = builder.add_text_field("subject", TEXT | STORED);
    let from = builder.add_text_field("from", TEXT | STORED);
    let to = builder.add_text_field("to", TEXT | STORED);
    let body = builder.add_text_field("body", TEXT | STORED);

    let schema = builder.build();
    let fields = SearchFields {
        message_id,
        account_id,
        date,
        subject,
        from,
        to,
        body,
    };

    (schema, fields)
}
