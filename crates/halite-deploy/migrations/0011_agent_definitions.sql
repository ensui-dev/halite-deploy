-- Projects defined on the agent (epic F1, story S1, D81): the display names, descriptions
-- and registry repositories an agent's config gives its projects, from its hello, as a JSON
-- array of {name, display_name?, description?, images?}. Where the agent lists images for a
-- project, they're used instead of the ones stored with the project here.
ALTER TABLE agents ADD COLUMN definitions TEXT NOT NULL DEFAULT '[]';
