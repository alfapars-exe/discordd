// Vite's import.meta.env, which the shared client code reads. HICHAT_SERVER_URL
// at build time replaces the default server.
const server = process.env.HICHAT_SERVER_URL;

module.exports = ({ types: t }) => ({
  visitor: {
    MetaProperty(path) {
      const parent = path.parentPath;
      const property = parent.isMemberExpression() || parent.isOptionalMemberExpression();
      if (!property || parent.get('property').node.name !== 'env') return;
      parent.replaceWith(
        t.objectExpression([
          t.objectProperty(t.identifier('DEV'), t.identifier('__DEV__')),
          t.objectProperty(t.identifier('BASE_URL'), t.stringLiteral('/')),
          t.objectProperty(t.identifier('VITE_UI_REDESIGN'), t.stringLiteral('true')),
          ...(server
            ? [t.objectProperty(t.identifier('VITE_SERVER_URL'), t.stringLiteral(server))]
            : []),
        ]),
      );
    },
  },
});
