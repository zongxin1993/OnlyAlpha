-- Node control retains the explicit grant for the two Product Command
-- invoker triggers. Run and Attempt history use the 0078 definer trigger.
REVOKE EXECUTE ON FUNCTION public.research_source_record(text,text,jsonb,text) FROM PUBLIC;
