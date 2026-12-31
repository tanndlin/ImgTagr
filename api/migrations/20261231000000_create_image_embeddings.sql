CREATE TABLE image_embeddings (
    image_id UUID PRIMARY KEY REFERENCES images (id) ON DELETE CASCADE,
    model TEXT NOT NULL,
    embedding REAL[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
