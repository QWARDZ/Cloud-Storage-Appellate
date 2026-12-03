ALTER TABLE folder_sessions
    ADD COLUMN setup_pending INTEGER NOT NULL DEFAULT 0 CHECK (setup_pending IN (0, 1));

ALTER TABLE members
    ADD COLUMN roster_active INTEGER NOT NULL DEFAULT 1 CHECK (roster_active IN (0, 1));

UPDATE members SET roster_active = 0 WHERE id IN ('pilot-avery-tan', 'pilot-jordan-lim');

INSERT INTO members (id, full_name, lookup_key) VALUES
    ('carl-nathaniel-onang', 'Carl Nathaniel Onang', 'carl nathaniel onang'),
    ('arian-rashmil-santiago', 'Arian Rashmil Santiago', 'arian rashmil santiago'),
    ('john-edward-bearneza', 'John Edward Bearneza', 'john edward bearneza'),
    ('arjun-deloterio', 'Arjun Deloterio', 'arjun deloterio'),
    ('blace-arianne-gunce', 'Blace Arianne Gunce', 'blace arianne gunce'),
    ('clarence-castro', 'Clarence Castro', 'clarence castro'),
    ('krystal-laura-latorilla-sangacena', 'Krystal Laura Latorilla Sangacena', 'krystal laura latorilla sangacena'),
    ('kyle-david-crisostomo', 'Kyle David Crisostomo', 'kyle david crisostomo'),
    ('christille-laurente', 'Christille Laurente', 'christille laurente'),
    ('windlyn-castro', 'Windlyn Castro', 'windlyn castro');
