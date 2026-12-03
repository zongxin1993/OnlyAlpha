# Integration Type and Configuration Contract

本文记录原产品 Integration Type 目录及配置边界。下文的 Factory 注册、产品目录和配置投影对应旧产品宿主。现行插件配置、身份、探测和凭据注入见 [WIT 与宿主核验契约](plugin-wit-host-contract.md)。

OnlyAlpha projects explicitly declared Integration Types from factories already registered by the DataSource and Broker Plugin SPI.
The catalog does not discover plugins, persist types, or infer product identity from Python classes.

```text
installed Plugin/factory
!= Integration Type
!= future Integration Instance
```

An Integration Type ID is a lowercase, dot-separated stable semantic identifier such as
`binance.spot.market_data`. It contains no package/class path, process identity, filesystem path, creation time, or `latest` alias.
The catalog supports deterministic list/category filtering and exact ID lookup only.

The version-1 configuration contract describes product-visible fields, typed defaults, secret requirements, display metadata, and
bounded validation metadata. It provides basic Product/Web validation metadata; the factory's `parse_config()` remains the sole
provider-specific semantic parser. L1 does not pass contract-shaped data to that parser and does not change runtime admission.

Secret declarations describe credential requirements without embedding values. The original runtime used environment-field references. In current WASM assembly, credentials are provided by the assembling host through the verified I/O boundary.

Probe metadata declares a future read-only validation capability; L1 never executes it. A `default_probe_instrument` is only a probe
input. It is not a Universe, allowlist, subscription list, or runtime DataSource configuration. Consumers continue to select runtime
instruments through the existing DataSource create/admission context.

`AGENT_PROVIDER` does not extend `OnlyPluginType` or add a Plugin entry-point group. The Product catalog publishes the stable
`openai.compatible.agent_provider` component contract, while executable parsing, Probe transport, Model Profile binding, and model I/O
belong to the owning Agent/provider boundary. [ADR 0150](adr/0150-product-layout-and-programmable-quant-assets.md) replaced the independent Agent deployment with research clients using the formal OnlyAlpha API. Integration identities and credential requirements are shared through public contracts. The retired backend-hosted C2 bound a restricted model adapter and exact configuration Revision for human-led authoring. Product API bootstrap tokens and node control remain infrastructure credentials and are outside this product Integration.

The Integration Type catalog is an in-memory deterministic projection of declared contracts on already registered factories. It is not
a PostgreSQL authority, does not create Integration instances, and disappears with the installed implementation that supplied it.
