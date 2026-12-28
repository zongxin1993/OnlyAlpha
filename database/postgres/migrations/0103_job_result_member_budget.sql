-- 发布仍只发生在获胜事务内。0 号行为单件原文或分块目录，不保存任何未发布候选。
ALTER TABLE public.job_result_member
    ADD COLUMN block_index integer NOT NULL DEFAULT 0,
    ADD COLUMN block_count integer NOT NULL DEFAULT 0,
    DROP CONSTRAINT job_result_member_pkey,
    ADD PRIMARY KEY (job_kind,run_id,member_key,block_index),
    ADD CONSTRAINT job_result_block_shape CHECK (
        block_index BETWEEN 0 AND block_count
        AND (block_count=0 OR (job_kind='BACKTEST' AND block_count>=2
          AND CASE WHEN block_index=0 THEN
             left(content,4)='OA1:' AND octet_length(content)=4+64::bigint*block_count
          ELSE octet_length(content) BETWEEN 1 AND 4194304 END))
    );

CREATE OR REPLACE FUNCTION public.job_publication_closure_guard() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE k text; id uuid; b public.job_frozen_binding%ROWTYPE; p public.job_publication%ROWTYPE;
 s text; spec text; admission text; attempt_state text; attempt_worker uuid; attempt_no integer;
 actual_fence bigint; expires timestamptz; ended timestamptz; actual_manifest jsonb;
 plan jsonb; members jsonb; roles text[];
BEGIN
  id=NEW.run_id;
  -- 每块受原表 SHA-256 检查保护。块序号和同一份描述符必须匹配本成员目录。
  IF TG_TABLE_NAME='job_result_member' THEN
    IF NEW.block_index>0 THEN
      IF NOT EXISTS (
        SELECT 1 FROM public.job_result_member h
        WHERE h.job_kind=NEW.job_kind AND h.run_id=id AND h.member_key=NEW.member_key
          AND h.block_index=0 AND h.block_count=NEW.block_count AND h.descriptor=NEW.descriptor
          AND substr(h.content,5+64*(NEW.block_index-1),64)=NEW.content_fingerprint
      ) THEN RAISE EXCEPTION 'JOB_BLOCK_MISMATCH'; END IF;
      RETURN NEW;
    END IF;
    -- 主键保证序号唯一，CHECK 限定区间，各块触发器再核对一致的总数。
    IF (SELECT count(*) FROM public.job_result_member m WHERE m.job_kind=NEW.job_kind
        AND m.run_id=id AND m.member_key=NEW.member_key)<>1::bigint+NEW.block_count
      THEN RAISE EXCEPTION 'JOB_BLOCKS_INCOMPLETE'; END IF;
  END IF;
  IF TG_TABLE_NAME IN ('research_run','research_run_attempt') THEN k='RESEARCH';
  ELSIF TG_TABLE_NAME IN ('backtest_run','backtest_run_attempt') THEN k='BACKTEST';
  ELSE k=NEW.job_kind; END IF;
  SELECT * INTO b FROM public.job_frozen_binding WHERE job_kind=k AND run_id=id;
  IF NOT FOUND THEN RETURN NEW; END IF;
  IF TG_OP='UPDATE' AND TG_TABLE_NAME IN ('research_run','backtest_run','research_run_attempt','backtest_run_attempt') THEN
    IF OLD.state IN ('COMPLETED','FAILED','CANCELLED','SUCCEEDED','EXPIRED') AND to_jsonb(OLD) IS DISTINCT FROM to_jsonb(NEW) THEN
      RAISE EXCEPTION 'JOB_TERMINAL_IMMUTABLE';
    END IF;
  END IF;
  IF k='RESEARCH' THEN
    SELECT state,specification_fingerprint,admission_resolution_fingerprint INTO s,spec,admission FROM public.research_run WHERE run_id=id;
  ELSE
    SELECT state,specification_fingerprint,admission_resolution_fingerprint INTO s,spec,admission FROM public.backtest_run WHERE run_id=id;
  END IF;
  IF s IS NULL OR spec<>b.specification_fingerprint OR admission<>b.admission_fingerprint THEN
    RAISE EXCEPTION 'JOB_RUN_BINDING_MISMATCH';
  END IF;
  -- 冻结登记和正式发布都核对完整计划。未发布的续租不重复解析绑定。
  IF TG_TABLE_NAME IN ('job_frozen_binding','job_publication') THEN
    plan := b.payload::jsonb->'result_plan';
    IF b.payload IS NOT JSON OBJECT WITH UNIQUE KEYS
        OR plan->>'kind' IS DISTINCT FROM k
        OR jsonb_typeof(plan->'members') IS DISTINCT FROM 'array'
        OR plan - ARRAY['kind','members'] IS DISTINCT FROM '{}'::jsonb THEN
      RAISE EXCEPTION 'JOB_RESULT_PLAN_INVALID';
    END IF;
    members := plan->'members';
    roles := CASE k
      WHEN 'RESEARCH' THEN ARRAY['CALCULATION_VALUES','CAUSAL_EVIDENCE','RESEARCH_REPORT','STATISTICS']
      WHEN 'BACKTEST' THEN ARRAY['CAUSAL_EVIDENCE','CLOSE_CURVE','ECONOMIC_RESULT','EXECUTION_FACTS']
    END;
    IF roles IS NULL OR jsonb_array_length(members)<>cardinality(roles)
        OR (SELECT array_agg(m->>'kind' ORDER BY ord)
              FROM jsonb_array_elements(members) WITH ORDINALITY AS entries(m,ord)) IS DISTINCT FROM roles THEN
      RAISE EXCEPTION 'JOB_RESULT_PLAN_MEMBERS';
    END IF;
    IF EXISTS (
      SELECT 1 FROM jsonb_array_elements(members) m
      WHERE (jsonb_typeof(m)='object'
        AND m->>'key'=lower((m->>'kind') COLLATE "C")
        AND jsonb_typeof(m->'schema')='string' AND m->>'schema' ~ '^[0-9a-f]{64}$'
        AND (m - ARRAY['key','kind','schema','rows','axis','axis_rule'])='{}'::jsonb
        AND CASE WHEN m->>'kind'='EXECUTION_FACTS' THEN
            m->'rows'='null'::jsonb AND m->'axis'='null'::jsonb
            AND jsonb_typeof(m->'axis_rule')='string' AND m->>'axis_rule' ~ '^[0-9a-f]{64}$'
          WHEN m->>'kind' IN ('CLOSE_CURVE','CALCULATION_VALUES','STATISTICS') THEN
            NOT (m ? 'axis_rule') AND jsonb_typeof(m->'rows')='number' AND m->>'rows' ~ '^[1-9][0-9]*$'
            AND jsonb_typeof(m->'axis')='string' AND m->>'axis' ~ '^[0-9a-f]{64}$'
          ELSE
            NOT (m ? 'axis_rule') AND m->'rows'='1'::jsonb AND m->'axis'='null'::jsonb
          END
      ) IS NOT TRUE
    ) THEN RAISE EXCEPTION 'JOB_RESULT_PLAN_DESCRIPTOR'; END IF;
  END IF;
  SELECT * INTO p FROM public.job_publication WHERE job_kind=k AND run_id=id;
  IF NOT FOUND THEN
    IF s='COMPLETED' OR EXISTS(SELECT 1 FROM public.job_result_member WHERE job_kind=k AND run_id=id) THEN
      RAISE EXCEPTION 'JOB_PUBLICATION_INCOMPLETE';
    END IF;
    RETURN NEW;
  END IF;
  IF s<>'COMPLETED' OR p.binding_fingerprint<>b.binding_fingerprint THEN RAISE EXCEPTION 'JOB_PUBLICATION_STATE_MISMATCH'; END IF;
  IF k='RESEARCH' THEN
    SELECT state,worker_instance_id,attempt_number,attempt_number::bigint,lease_expires_at,finished_at
    INTO attempt_state,attempt_worker,attempt_no,actual_fence,expires,ended FROM public.research_run_attempt
    WHERE run_id=id AND attempt_id=p.attempt_id;
  ELSE
    SELECT a.state,a.worker_instance_id,a.attempt_number,a.fencing_token,a.lease_expires_at,a.finished_at
    INTO attempt_state,attempt_worker,attempt_no,actual_fence,expires,ended FROM public.backtest_run_attempt a
    WHERE a.run_id=id AND a.attempt_id=p.attempt_id;
  END IF;
  IF attempt_state IS DISTINCT FROM 'SUCCEEDED' OR attempt_worker IS DISTINCT FROM p.worker_id
    OR attempt_no IS DISTINCT FROM p.attempt_number OR actual_fence IS DISTINCT FROM p.fence
    OR ended IS NULL OR expires IS NULL OR ended>=expires THEN RAISE EXCEPTION 'JOB_ATTEMPT_MISMATCH'; END IF;
  members := b.payload::jsonb->'result_plan'->'members';
  IF (SELECT count(*) FROM public.job_result_member WHERE job_kind=k AND run_id=id AND block_index=0)
    IS DISTINCT FROM jsonb_array_length(members) THEN RAISE EXCEPTION 'JOB_MEMBERS_INCOMPLETE'; END IF;
  -- 除收尾时补齐事实序列的轴和行数，所有描述符必须与冻结项完全相同。
  IF EXISTS (
    SELECT 1 FROM jsonb_array_elements(members) expected
    LEFT JOIN public.job_result_member m ON m.job_kind=k AND m.run_id=id AND m.block_index=0 AND m.member_key=expected->>'key'
    WHERE m.member_key IS NULL OR m.descriptor IS NOT JSON OBJECT WITH UNIQUE KEYS
      OR (CASE WHEN expected->>'kind'='EXECUTION_FACTS' THEN
        (m.descriptor::jsonb - ARRAY['rows','axis']) = (expected - ARRAY['rows','axis'])
        AND jsonb_typeof(m.descriptor::jsonb->'rows')='number'
        AND m.descriptor::jsonb->>'rows' ~ '^(0|[1-9][0-9]*)$'
        AND jsonb_typeof(m.descriptor::jsonb->'axis')='string'
        AND m.descriptor::jsonb->>'axis' ~ '^[0-9a-f]{64}$'
      ELSE m.descriptor::jsonb=expected END) IS NOT TRUE
  ) THEN RAISE EXCEPTION 'JOB_MEMBER_BINDING_MISMATCH'; END IF;
  SELECT jsonb_agg(jsonb_build_object('key',member_key,'descriptor_fingerprint',encode(sha256(convert_to(descriptor,'UTF8')),'hex'),'content_fingerprint',content_fingerprint) ORDER BY member_key COLLATE "C")
    INTO actual_manifest FROM public.job_result_member WHERE job_kind=k AND run_id=id AND block_index=0;
  IF p.manifest_payload IS NOT JSON OBJECT WITH UNIQUE KEYS
      OR p.manifest_payload::jsonb IS DISTINCT FROM jsonb_build_object('contract','PG_JOB_RESULT_V1','binding_fingerprint',b.binding_fingerprint,'members',actual_manifest)
    THEN RAISE EXCEPTION 'JOB_MANIFEST_MISMATCH'; END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION public.job_publication_closure_guard() FROM PUBLIC;
