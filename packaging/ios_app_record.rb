# Verify the exact App Store Connect record before delivering the signed IPA.
require "base64"
require "json"
require "net/http"
require "openssl"
require "uri"

app_id = ENV.fetch("IOS_APP_STORE_ID")
abort "Invalid numeric App Store Connect app ID." unless /\A[0-9]+\z/.match?(app_id)
bundle = ENV.fetch("IOS_BUNDLE_ID")
issuer = ENV.fetch("ASC_ISSUER_ID")
key_id = ENV.fetch("ASC_KEY_ID")
key = OpenSSL::PKey.read(File.binread(ARGV.fetch(0)))

encode = ->(bytes) { Base64.urlsafe_encode64(bytes, padding: false) }
now = Time.now.to_i
header = { alg: "ES256", kid: key_id, typ: "JWT" }
claims = { iss: issuer, iat: now, exp: now + 300, aud: "appstoreconnect-v1" }
message = [header, claims].map { |part| encode.call(JSON.generate(part)) }.join(".")
der = key.sign(OpenSSL::Digest.new("SHA256"), message)
signature = OpenSSL::ASN1.decode(der).value.map { |part| part.value.to_s(2).rjust(32, "\x00") }.join
abort "Expected an Apple ES256 API key." unless signature.bytesize == 64

uri = URI("https://api.appstoreconnect.apple.com/v1/apps/#{app_id}")
uri.query = URI.encode_www_form("fields[apps]" => "bundleId")
request = Net::HTTP::Get.new(uri)
request["Authorization"] = "Bearer #{message}.#{encode.call(signature)}"
response = Net::HTTP.start(uri.host, uri.port, use_ssl: true, open_timeout: 10, read_timeout: 30) { |http| http.request(request) }
abort "App Store Connect record lookup failed (HTTP #{response.code})." unless response.is_a?(Net::HTTPSuccess)
app = JSON.parse(response.body).fetch("data")
abort "The App Store record does not match the signed application." unless app.fetch("id") == app_id && app.fetch("attributes").fetch("bundleId") == bundle
puts "Verified the App Store Connect app record."
