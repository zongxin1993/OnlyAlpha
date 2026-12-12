-- Provenance of the explicit Integration-bound import of an official Spot archive.
CREATE TABLE public.binance_spot_archive_acquisition (
    acquisition_id text PRIMARY KEY REFERENCES public.market_acquisition_intent(acquisition_id),
    integration_id uuid NOT NULL,
    integration_revision text NOT NULL,
    archive_sha256 text NOT NULL CHECK (archive_sha256 ~ '^[0-9a-f]{64}$'),
    checksum_sha256 text NOT NULL CHECK (checksum_sha256 ~ '^[0-9a-f]{64}$'),
    member_sha256 text NOT NULL CHECK (member_sha256 ~ '^[0-9a-f]{64}$'),
    exchange_info_sha256 text NOT NULL CHECK (exchange_info_sha256 ~ '^[0-9a-f]{64}$'),
    FOREIGN KEY (integration_id,integration_revision)
        REFERENCES public.integration_revision(integration_id,revision_fingerprint)
);
CREATE TRIGGER binance_spot_archive_acquisition_immutable
    BEFORE UPDATE OR DELETE OR TRUNCATE ON public.binance_spot_archive_acquisition
    FOR EACH STATEMENT EXECUTE FUNCTION public.private_asset_revision_immutable();
GRANT SELECT,INSERT ON public.binance_spot_archive_acquisition TO onlyalpha_node_control;
