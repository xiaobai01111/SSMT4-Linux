-- Reuse selective media and change pages, but never make an import token a managed-installation token.
ALTER TABLE game_directory_updates ADD COLUMN repair TEXT
    CHECK (repair IN ('managed','publisherOnly','insufficientEvidence','cancelled'));
ALTER TABLE game_directory_updates ADD COLUMN repair_proof TEXT CHECK (json_type(repair_proof)='object');

DROP TRIGGER game_directory_update_rebound;
CREATE TRIGGER game_directory_update_rebound AFTER UPDATE OF entry ON game_directory_imports
WHEN OLD.entry<>NEW.entry BEGIN
    UPDATE game_directory_updates SET current=0 WHERE current=1 AND game_id=OLD.game_id AND repair IS NULL;
END;

DROP TRIGGER game_directory_update_unbound;
CREATE TRIGGER game_directory_update_unbound AFTER DELETE ON game_directory_imports BEGIN
    UPDATE game_directory_updates SET current=0 WHERE current=1 AND game_id=OLD.game_id AND repair IS NULL;
END;

CREATE TRIGGER managed_game_repair_uninstalled AFTER DELETE ON game_installations BEGIN
    UPDATE game_directory_updates SET current=0 WHERE current=1 AND game_id=OLD.game_id AND job_id=OLD.job_id AND repair IS NOT NULL;
END;
