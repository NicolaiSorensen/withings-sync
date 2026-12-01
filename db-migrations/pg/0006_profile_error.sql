-- Body composition is computed from the profile (sex, height, age, athlete mode), not
-- measured: a weigh-in made under a wrong profile keeps a right weight but wrong derived
-- values, and Withings never recomputes them. `profile_derived` names the types that come
-- from the profile; a `profile_error` row marks one person's derived values before
-- `until` as wrong. Raw signals (impedance, balance) and weight are measured, so never.
ALTER TABLE measure_type ADD COLUMN IF NOT EXISTS profile_derived boolean NOT NULL DEFAULT false;
UPDATE measure_type SET profile_derived = true
 WHERE code IN (5, 6, 8, 76, 77, 88, 93, 94, 95, 122, 170, 226, 227);

CREATE TABLE IF NOT EXISTS profile_error (
  person_id bigint      PRIMARY KEY REFERENCES person (id),
  until     timestamptz NOT NULL,
  reason    text        NOT NULL
);

CREATE OR REPLACE VIEW measure_value AS
SELECT g.grpid,
       g.person_id,
       g.ts,
       m.type_code,
       t.name AS type_name,
       trim_scale((m.value::numeric) * power(10::numeric, m.unit)) AS value,
       g.deleted_at IS NOT NULL AS deleted,
       coalesce(t.profile_derived, false)
         AND EXISTS (SELECT 1 FROM profile_error e
                      WHERE e.person_id = g.person_id AND g.ts < e.until) AS wrong_profile
FROM measure_group g
JOIN measure m ON m.grpid = g.grpid
LEFT JOIN measure_type t ON t.code = m.type_code;
