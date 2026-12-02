-- Values a sealed secret's steps may give their components' inputs
-- (design/components.md, section 8): an input name to the values allowed,
-- such as {"registry": ["https://npm.acme.internal/"]}. A component's
-- destination inputs with no pin take only their default.
SET LOCAL lock_timeout = '5s';
ALTER TABLE secrets ADD COLUMN pins jsonb NOT NULL DEFAULT '{}';
