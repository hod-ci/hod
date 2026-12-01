# hod/maven-settings (component.yaml). The values are escaped for XML.
set -eu
xml() { sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g; s/"/\&quot;/g'; }
id=$(printf '%s' "$HOD_INPUT_SERVER_ID" | xml)
user=$(printf '%s' "$HOD_INPUT_USERNAME" | xml)
pass=$(xml <"$HOD_SECRETS/MAVEN_PASSWORD")
cat >"$HOD_EXPORT_FILES/settings" <<XML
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
printf '%s' "$HOD_INPUT_SERVER_ID" >"$HOD_OUTPUTS/server_id"
