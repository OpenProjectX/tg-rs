FROM ubuntu:26.04
RUN echo "slapd slapd/no_configuration boolean true" | debconf-set-selections && \
    apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends slapd ldap-utils && \
    mkdir -p /run/slapd /var/lib/ldap
COPY deploy/host/slapd.conf /etc/ldap/slapd.conf
COPY deploy/host/directory.ldif /directory.ldif
CMD ["slapd","-d","0","-h","ldapi:///","-f","/etc/ldap/slapd.conf"]
