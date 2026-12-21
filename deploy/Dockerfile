# 构建上下文只放本批已核实的单个静态 Linux ELF，A、B 分别装配。
FROM scratch
COPY --chmod=0555 OnlyAlpha /OnlyAlpha
USER 65534:65534
WORKDIR /
ENTRYPOINT ["/OnlyAlpha"]
