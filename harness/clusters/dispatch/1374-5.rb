# Issue: rigor-rs#1374 (https://github.com/rigortype/rigor-rs/issues/1374)
# Subcluster: builder
# probe-project: 1374-openssl-integer
# Row provenance: comment 1 variant: self-type OpenSSL::ASN1::Integer. The issue says C.new.i(1) is lost the same way. def self.y is kept from the spelled sig.
# Recorded reference/port tuples from the issue:
#   reference wrong-arity for i on C; head silent

C.new.i(1)
