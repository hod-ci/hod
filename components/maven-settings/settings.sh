# kiln/maven-settings (component.yaml). The values are escaped for XML.
set -eu
xml() { sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g; s/"/\&quot;/g'; }
id=$(printf '%s' "$KILN_INPUT_SERVER_ID" | xml)
user=$(printf '%s' "$KILN_INPUT_USERNAME" | xml)
pass=$(xml <"$KILN_SECRETS/MAVEN_PASSWORD")
cat >"$KILN_EXPORT_FILES/settings" <<XML
<settings>
  <servers>
    <server>
      <id>$id</id>
      <username>$user</username>
      <password>$pass</password>
    </server>
  </servers>
</settings>
XML
printf '%s' "$KILN_INPUT_SERVER_ID" >"$KILN_OUTPUTS/server_id"
