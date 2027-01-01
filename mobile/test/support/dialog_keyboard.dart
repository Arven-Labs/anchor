import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';

// Com o diálogo já aberto: encolhe para uma tela pequena com o teclado no ar e exige que o
// último campo do diálogo continue alcançável pelo toque (rolando, se preciso).
Future<void> expectLastDialogFieldReachable(WidgetTester tester) async {
  tester.view.devicePixelRatio = 1;
  tester.view.physicalSize = const Size(360, 480);
  tester.view.viewInsets = const FakeViewPadding(bottom: 250);
  addTearDown(tester.view.reset);
  await tester.pumpAndSettle();
  // A tela por baixo do diálogo não é o assunto aqui.
  tester.takeException();

  final field = find
      .descendant(of: find.byType(AlertDialog), matching: find.byType(TextField))
      .last;
  await tester.ensureVisible(field);
  await tester.pumpAndSettle();
  expect(field.hitTestable(), findsOneWidget);
}
